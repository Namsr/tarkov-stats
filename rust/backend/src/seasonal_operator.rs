use crate::{
    config, http, now_ms, seasonal_capture, seasonal_lifecycle,
    seasonal_wire::{Contract, Options},
    tracked_profile_sync::{self, Profile},
    tracked_pve_http::{Auth, Source, configured_path},
};
use axum::{
    Json, Router,
    body::to_bytes,
    extract::{Request, State},
    http::{HeaderValue, StatusCode},
    response::{IntoResponse, Response},
    routing::{any, post},
};
use serde_json::{Value, json};
use std::{collections::HashMap, env, path::PathBuf, sync::Arc, time::Duration};
use tokio::sync::Semaphore;
use url::Url;

const PATH: &str = "/api/operator/seasonal/profile-sync";
const SLUG: &str = "pvp-season";

pub(crate) struct Cycle {
    id: String,
    start: i64,
    end: Option<i64>,
    contract: Contract,
    template: String,
    feed: Url,
}
impl Cycle {
    pub(crate) fn settings(now: i64) -> Option<Self> {
        let mut vars = env::vars().collect::<HashMap<_, _>>();
        if vars.get("SEASONAL_COLLECTION_SOURCE")?.as_str() != "json_feed" {
            return None;
        }
        // A confirmed scanner may warm a configured cycle before it goes public.
        vars.insert("SEASONAL_ENABLED".into(), "true".into());
        // Validate the resolved static feed/index paths just as the collector does.
        for key in ["SEASONAL_PROFILE_UPDATED_URL", "SEASONAL_PROFILE_INDEX_URL"] {
            let value = vars.get_mut(key)?;
            *value = value.replace("{mode}", SLUG);
        }
        let config = config::Config::from_map(&vars);
        let id = config.available_cycle.clone()?;
        if !config.ready(&id, now) {
            return None;
        }
        let start = config.cycle_starts_at(&id)?;
        let end = vars
            .get("SEASONAL_ENDS_AT")
            .and_then(|x| config::timestamp(x));
        let template = vars.get("SEASONAL_PROFILE_URL_TEMPLATE")?.to_owned();
        let example = endpoint(&template, 1)?;
        let contract = if example.path() == "/pvp-season/1.json"
            && example.query().is_none()
            && example.fragment().is_none()
        {
            Contract::DirectProfile
        } else {
            match vars.get("SEASONAL_UPSTREAM_CONTRACT")?.as_str() {
                "game_mode" => Contract::GameMode,
                "profile_section" => Contract::ProfileSection,
                "direct_profile" => Contract::DirectProfile,
                _ => return None,
            }
        };
        let feed = Url::parse(vars.get("SEASONAL_PROFILE_UPDATED_URL")?).ok()?;
        Some(Self {
            id,
            start,
            end,
            contract,
            template,
            feed,
        })
    }
    pub(crate) fn starts_at(&self) -> i64 {
        self.start
    }
    pub(crate) fn feed_url(&self) -> &Url {
        &self.feed
    }
    pub(crate) fn id(&self) -> &str {
        &self.id
    }
    pub(crate) fn url(&self, aid: i64) -> Option<Url> {
        endpoint(&self.template, aid)
    }
    pub(crate) fn options(&self) -> Options {
        Options::collector(self.id.clone(), self.start, self.end, self.contract)
    }
}
pub(crate) fn endpoint(template: &str, aid: i64) -> Option<Url> {
    if !template.contains("{aid}") {
        return None;
    }
    let url = Url::parse(
        &template
            .replace("{mode}", SLUG)
            .replace("{aid}", &aid.to_string()),
    )
    .ok()?;
    (url.scheme() == "https"
        && url.host_str() == Some("players.tarkov.dev")
        && url.username().is_empty()
        && url.password().is_none_or(str::is_empty))
    .then_some(url)
}
struct Operator {
    auth: Auth,
    source: Option<Source>,
    progression: PathBuf,
    players: PathBuf,
    gate: Arc<Semaphore>,
}
fn response(status: StatusCode, body: Value) -> Response {
    let mut result = (status, Json(body)).into_response();
    result
        .headers_mut()
        .insert("cache-control", HeaderValue::from_static("no-store"));
    result
        .headers_mut()
        .insert("referrer-policy", HeaderValue::from_static("no-referrer"));
    result
}
fn error(status: StatusCode, message: &str) -> Response {
    response(status, json!({"error":message}))
}
fn number(request: &Value, key: &str) -> Option<i64> {
    crate::tarkov_profile_parser::number(request.get(key)?)
        .filter(|n| n.fract() == 0.0 && (1.0..=9_007_199_254_740_991.0).contains(n))
        .map(|n| n as i64)
}
async fn route(State(state): State<Arc<Operator>>, request: Request) -> Response {
    if !state.auth.allowed(&request) {
        return error(StatusCode::UNAUTHORIZED, "Unauthorized");
    }
    let Some(cycle) = Cycle::settings(now_ms()) else {
        return error(StatusCode::NOT_FOUND, "Seasonal JSON feed unavailable");
    };
    let parsed = tokio::time::timeout(Duration::from_secs(2), to_bytes(request.into_body(), 8192))
        .await
        .ok()
        .and_then(Result::ok)
        .and_then(|bytes| {
            serde_json::from_slice::<Value>(
                bytes.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(&bytes),
            )
            .ok()
        });
    let Some(body) = parsed.filter(|v| v.is_object() || v.is_array()) else {
        return error(StatusCode::BAD_REQUEST, "Invalid JSON");
    };
    let (Some(aid), Some(expected), true) = (
        number(&body, "aid"),
        number(&body, "expectedUpdatedAt"),
        body["cycleId"] == cycle.id,
    ) else {
        return error(StatusCode::BAD_REQUEST, "Invalid Seasonal capture");
    };
    let Ok(permit) = state.gate.clone().try_acquire_owned() else {
        return error(
            StatusCode::SERVICE_UNAVAILABLE,
            "Seasonal profile capture failed",
        );
    };
    let Some((source, url)) = state.source.as_ref().zip(endpoint(&cycle.template, aid)) else {
        return error(
            StatusCode::SERVICE_UNAVAILABLE,
            "Seasonal upstream endpoint is not configured",
        );
    };
    let request_url = source.seasonal_profile_url(url);
    let raw = match tracked_profile_sync::fetch(&source.client, &request_url).await {
        Ok(Profile::Missing) => return error(StatusCode::NOT_FOUND, "Seasonal profile not found"),
        Ok(Profile::Found(raw)) => raw,
        Err("public profile returned invalid JSON") => {
            return error(StatusCode::BAD_GATEWAY, "Invalid Seasonal profile payload");
        }
        Err(_) => return error(StatusCode::BAD_GATEWAY, "Failed to fetch Seasonal profile"),
    };
    let result = tokio::task::spawn_blocking(move || -> Option<Value> {
        let _permit = permit;
        let profile = serde_json::from_str(raw.get()).ok()?;
        let hours = seasonal_lifecycle::trusted(&state.players, aid).ok()?;
        let at = now_ms();
        let result = seasonal_capture::store(
            &state.progression,
            &profile,
            &cycle.options(),
            aid,
            expected,
            at,
            Some(seasonal_capture::Lifecycle {
                hours,
                fence: None,
                finish: None,
            }),
        )
        .ok()?;
        if result["capture"]["inserted"] == true {
            tracked_profile_sync::mark_average_dirty(&format!("seasonal:{}", cycle.id), at);
        }
        Some(result)
    })
    .await;
    let Ok(Some(result)) = result else {
        return error(
            StatusCode::SERVICE_UNAVAILABLE,
            "Seasonal profile storage unavailable",
        );
    };
    if result["ok"] == true {
        response(
            StatusCode::OK,
            json!({"state":result["state"],"profileUpdatedAt":result["profileUpdatedAt"],"capture":result["capture"]}),
        )
    } else {
        match result["code"].as_str() {
            Some("version_mismatch") => error(
                StatusCode::CONFLICT,
                "Seasonal profile is older than requested version",
            ),
            Some("account_mismatch") => {
                error(StatusCode::BAD_GATEWAY, "Seasonal profile account mismatch")
            }
            Some("cycle_unavailable" | "cycle_changed") => error(
                StatusCode::SERVICE_UNAVAILABLE,
                "Seasonal profile storage unavailable",
            ),
            _ => error(StatusCode::BAD_GATEWAY, "Invalid Seasonal profile payload"),
        }
    }
}
async fn options() -> Response {
    let mut result = StatusCode::NO_CONTENT.into_response();
    result
        .headers_mut()
        .insert("allow", HeaderValue::from_static("OPTIONS, POST"));
    result
}
pub(crate) fn router() -> Router {
    Router::new()
        .route(
            PATH,
            post(route)
                .options(options)
                .fallback(http::method_not_allowed),
        )
        .route("/api/operator/seasonal/profile-sync/", any(http::trailing))
        .with_state(Arc::new(Operator {
            auth: Auth::new(),
            source: Source::connect(),
            progression: configured_path(
                &["PROGRESSION_SQLITE_PATH", "PROGRESSION_DB_PATH"],
                "/data/progression.db",
            ),
            players: configured_path(&["SQLITE_PATH"], "/data/players.db"),
            gate: Arc::new(Semaphore::new(4)),
        }))
}
