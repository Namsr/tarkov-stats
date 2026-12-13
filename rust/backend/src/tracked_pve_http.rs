use crate::{
    http,
    snapshot_normalization::Mode,
    tarkov_profile_parser, tarkov_xp_reference,
    tracked_profile_sync::{self, Job, Profile},
};
use axum::{
    Json, Router,
    body::to_bytes,
    extract::{Request, State},
    http::{HeaderValue, StatusCode},
    response::{IntoResponse, Response},
    routing::{any, post},
};
use ring::hmac;
use serde_json::{Value, json};
use std::{env, path::PathBuf, sync::Arc, time::Duration};
use tokio::sync::Semaphore;

const PATH: &str = "/api/operator/pve/profile-sync";
const MAX_SAFE: f64 = 9_007_199_254_740_991.0;

#[derive(Clone)]
pub(crate) struct Source {
    pub(crate) client: reqwest::Client,
    #[cfg(debug_assertions)]
    test_origin: Option<String>,
}
impl Source {
    pub(crate) fn connect() -> Option<Self> {
        // Test binaries can use a controlled loopback fixture, never a request
        // URL or arbitrary host. This path is compiled out of release.
        #[cfg(debug_assertions)]
        if env::var("NODE_ENV").as_deref() == Ok("test")
            && let Ok(raw) = env::var("RUST_PVE_SYNC_TEST_ORIGIN")
        {
            let origin = url::Url::parse(&raw).ok()?;
            if origin.scheme() != "http"
                || origin.host_str() != Some("127.0.0.1")
                || origin.port().is_none()
                || origin.path() != "/"
                || origin.query().is_some()
                || origin.fragment().is_some()
                || !origin.username().is_empty()
                || origin.password().is_some()
            {
                return None;
            }
            // Install the same TLS provider even when the fixture itself
            // deliberately uses cleartext on loopback.
            let _ = tarkov_xp_reference::client().ok()?;
            return Some(Self {
                client: reqwest::Client::builder()
                    .no_proxy()
                    .timeout(Duration::from_secs(8))
                    .redirect(reqwest::redirect::Policy::none())
                    .build()
                    .ok()?,
                test_origin: Some(origin.origin().ascii_serialization()),
            });
        }
        Some(Self {
            client: tarkov_xp_reference::client().ok()?,
            #[cfg(debug_assertions)]
            test_origin: None,
        })
    }
    pub(crate) fn feed_url(&self, mode: Mode) -> String {
        #[cfg(debug_assertions)]
        if let Some(origin) = &self.test_origin {
            return format!(
                "{origin}/{}/updated.json",
                match mode {
                    Mode::Pve => "pve",
                    Mode::Regular => "profile",
                }
            );
        }
        mode.feed_url().to_owned()
    }
    pub(crate) fn url(&self, aid: i64) -> String {
        self.url_mode(Mode::Pve, aid)
    }
    pub(crate) fn url_mode(&self, mode: Mode, aid: i64) -> String {
        #[cfg(debug_assertions)]
        if let Some(origin) = &self.test_origin {
            return format!(
                "{origin}/{}/{aid}.json",
                match mode {
                    Mode::Regular => "profile",
                    Mode::Pve => "pve",
                }
            );
        }
        tracked_profile_sync::url(mode, aid)
    }
    pub(crate) fn arena_feed_url(&self) -> String {
        #[cfg(debug_assertions)]
        if let Some(origin) = &self.test_origin {
            return format!("{origin}/arena/updated.json");
        }
        crate::arena_feed::URL.to_owned()
    }
    pub(crate) fn arena_url(&self, aid: i64) -> String {
        #[cfg(debug_assertions)]
        if let Some(origin) = &self.test_origin {
            return format!("{origin}/arena/{aid}.json");
        }
        format!("https://players.tarkov.dev/arena/{aid}.json")
    }
    pub(crate) fn seasonal_profile_url(&self, mut url: url::Url) -> String {
        let pairs = url
            .query_pairs()
            .into_owned()
            .filter(|(key, _)| key != "v")
            .collect::<Vec<_>>();
        url.set_query(None);
        if !pairs.is_empty() {
            url.query_pairs_mut().extend_pairs(pairs);
        }
        url.set_fragment(None);
        #[cfg(debug_assertions)]
        if let Some(origin) = &self.test_origin {
            let test = url::Url::parse(origin).expect("validated fixture origin");
            url.set_scheme("http").expect("fixture HTTP scheme");
            url.set_host(test.host_str())
                .expect("fixture loopback host");
            url.set_port(test.port()).expect("fixture loopback port");
        }
        url.to_string()
    }
    pub(crate) fn levels_url(&self) -> String {
        #[cfg(debug_assertions)]
        if let Some(origin) = &self.test_origin {
            return format!("{origin}/regular/items");
        }
        tarkov_xp_reference::URL.to_owned()
    }
}
pub(crate) struct Auth {
    key: hmac::Key,
    expected: Option<hmac::Tag>,
}
impl Auth {
    pub(crate) fn new() -> Self {
        let key = hmac::Key::new(hmac::HMAC_SHA256, b"tarkovstats.operator.bearer.v1");
        let expected = env::var("PROFILE_REFRESH_SECRET")
            .ok()
            .filter(|value| value.encode_utf16().count() >= 32)
            .map(|secret| hmac::sign(&key, secret.as_bytes()));
        Self { key, expected }
    }
    pub(crate) fn allowed(&self, request: &Request) -> bool {
        let bearer = request
            .headers()
            .get("authorization")
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.strip_prefix("Bearer "));
        self.expected
            .as_ref()
            .zip(bearer)
            .is_some_and(|(tag, token)| {
                hmac::verify(&self.key, token.as_bytes(), tag.as_ref()).is_ok()
            })
    }
}
struct Pve {
    auth: Auth,
    source: Option<Source>,
    progression: PathBuf,
    players: PathBuf,
    pending: Arc<Semaphore>,
}
pub(crate) fn configured_path(names: &[&str], default: &str) -> PathBuf {
    names
        .iter()
        .find_map(|name| env::var_os(name).filter(|path| !path.is_empty()))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(default))
}
fn respond(status: StatusCode, data: Value) -> Response {
    let mut result = (status, Json(data)).into_response();
    result
        .headers_mut()
        .insert("cache-control", HeaderValue::from_static("no-store"));
    result
        .headers_mut()
        .insert("referrer-policy", HeaderValue::from_static("no-referrer"));
    result
}
fn error(status: StatusCode, message: &str) -> Response {
    respond(status, json!({"error":message}))
}
fn unavailable() -> Response {
    error(
        StatusCode::SERVICE_UNAVAILABLE,
        "PvE profile capture failed",
    )
}
async fn input(request: Request) -> Option<(i64, i64)> {
    let bytes = tokio::time::timeout(Duration::from_secs(2), to_bytes(request.into_body(), 8192))
        .await
        .ok()?
        .ok()?;
    let value: Value =
        serde_json::from_slice(bytes.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(&bytes)).ok()?;
    let positive = |name| {
        tarkov_profile_parser::number(value.get(name)?)
            .filter(|n| n.fract() == 0.0 && (1.0..=MAX_SAFE).contains(n))
            .map(|n| n as i64)
    };
    let aid = positive("aid")?;
    let version =
        tarkov_profile_parser::profile_updated_at(&json!(positive("expectedUpdatedAt")?))?;
    Some((aid, version))
}
async fn route(State(state): State<Arc<Pve>>, request: Request) -> Response {
    if !state.auth.allowed(&request) {
        return error(StatusCode::UNAUTHORIZED, "Unauthorized");
    }
    let Some((aid, expected)) = input(request).await else {
        return error(StatusCode::BAD_REQUEST, "Invalid PvE capture");
    };
    let Ok(permit) = state.pending.clone().try_acquire_owned() else {
        return unavailable();
    };
    let Some(source) = &state.source else {
        return unavailable();
    };
    let raw = match tracked_profile_sync::fetch(&source.client, &source.url(aid)).await {
        Ok(Profile::Missing) => {
            return respond(StatusCode::NOT_FOUND, json!({"state":"not_found"}));
        }
        Ok(Profile::Found(profile)) => profile,
        Err(_) => return unavailable(),
    };
    let job = Job {
        progression: state.progression.clone(),
        players: state.players.clone(),
        mode: Mode::Pve,
        aid,
        expected,
    };
    let worked = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        tracked_profile_sync::sync_raw(&job, &raw).map_err(|error| {
            eprintln!(
                "native PvE profile capture failed: {:?}",
                error
                    .downcast_ref::<rusqlite::Error>()
                    .and_then(rusqlite::Error::sqlite_error_code)
            );
        })
    })
    .await;
    let Ok(Ok(mut data)) = worked else {
        return unavailable();
    };
    if let Some(fields) = data.as_object_mut() {
        fields.remove("playersState");
    }
    let status = if data.get("actualUpdatedAt").is_some() {
        StatusCode::CONFLICT
    } else {
        StatusCode::OK
    };
    respond(status, data)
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
        .route("/api/operator/pve/profile-sync/", any(http::trailing))
        .with_state(Arc::new(Pve {
            auth: Auth::new(),
            source: Source::connect(),
            progression: configured_path(
                &["PROGRESSION_SQLITE_PATH", "PROGRESSION_DB_PATH"],
                "/data/progression.db",
            ),
            players: configured_path(&["SQLITE_PATH"], "/data/players.db"),
            pending: Arc::new(Semaphore::new(4)),
        }))
}
