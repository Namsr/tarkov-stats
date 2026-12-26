use super::{Ui, browser::StyledPage, compare_page::profile_consumers_native, language};
use crate::{compute::Worker, config::Config};
use axum::{
    body::Body,
    extract::{Path, State},
    http::{HeaderMap, HeaderValue, Method, Request, StatusCode},
    response::{IntoResponse, Response},
};
use serde_json::{Value, json};
use std::{collections::HashMap, time::Duration};

#[derive(Clone)]
pub(super) struct PlayerPage {
    config: Config,
    bundle: StyledPage,
    worker: Worker,
}

impl PlayerPage {
    pub(super) fn start(config: &Config, worker: Worker) -> Result<Self, String> {
        if !profile_consumers_native() {
            return Err(
                "Player SSR requires native profile, cohort, risk and progression APIs".into(),
            );
        }
        let bundle = StyledPage::load(
            "player",
            "Player",
            "RUST_PLAYER_UI_ASSETS",
            "public/_rust/client/player",
            &[],
        )?;
        Ok(Self {
            config: config.clone(),
            bundle,
            worker,
        })
    }

    async fn player_cycle(&self, aid: i64, query: Option<&str>) -> Option<String> {
        let selected = cycle(&self.config, query)?;
        let seasons = self.config.public_seasons(crate::now_ms());
        if seasons.len() < 2
            || url::form_urlencoded::parse(query.unwrap_or_default().as_bytes())
                .any(|(key, _)| key == "cycle")
        {
            return Some(selected);
        }
        let newest = tokio::task::spawn_blocking(move || {
            let path = crate::tracked_pve_http::configured_path(
                &["PROGRESSION_SQLITE_PATH","PROGRESSION_DB_PATH"],"/data/progression.db");
            let db = rusqlite::Connection::open_with_flags(path,rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).ok()?;
            let mut stmt = db.prepare("SELECT EXISTS(SELECT 1 FROM player_profiles WHERE mode='seasonal' AND cycle_id=?1 AND aid=?2)").ok()?;
            for season in seasons {
                if stmt.query_row(rusqlite::params![season.cycle_id,aid],|r|r.get::<_,bool>(0)).ok()? {
                    return Some(season.cycle_id);
                }
            }
            None
        }).await.ok().flatten();
        newest.or(Some(selected))
    }

    async fn stored_regular_overview(&self, aid: i64) -> Option<Value> {
        // Render the shell immediately rather than queue an optional preview.
        if !self.worker.is_idle() {
            return None;
        }
        let saved = tokio::time::timeout(
            Duration::from_millis(150),
            self.worker
                .compute(json!({"kind":"stored_pvp_snapshot_v2","args":[aid]})),
        )
        .await
        .ok()?
        .ok()?
        .value;
        if saved["aid"].as_i64() != Some(aid) || saved["mode"] != "regular" {
            return None;
        }
        let stats = saved["stats"].as_object()?;
        let metric = |key| {
            stats
                .get(key)
                .filter(|value| value.is_number())
                .cloned()
                .unwrap_or_default()
        };
        let nickname = stats.get("nickname").and_then(Value::as_str).unwrap_or("");
        let kd = (stats.get("pvpStatsKnown").and_then(Value::as_bool) != Some(false))
            .then(|| metric("pmcKdRatio"));
        let survived = stats
            .get("regularRiskInputs")
            .and_then(|input| input.get("survived"));
        let survival = (!survived.is_some_and(Value::is_null)).then(|| metric("pmcSurvivalRate"));
        Some(json!({
            "nickname":nickname,"pmcKdRatio":kd,"pmcSurvivalRate":survival,
            "pmcRaids":metric("pmcRaids"),"hoursPlayed":metric("hoursPlayed")
        }))
    }
}

fn cycle(config: &Config, query: Option<&str>) -> Option<String> {
    let mut cycles = url::form_urlencoded::parse(query.unwrap_or_default().as_bytes())
        .filter_map(|(name, value)| (name == "cycle").then_some(value));
    let first = cycles.next();
    // The existing catch-all treats a repeated ?cycle as an absent choice.
    let requested = (cycles.next().is_none())
        .then_some(first)
        .flatten()
        .filter(|value| !value.is_empty());
    let id = requested.as_deref().or(config.available_cycle.as_deref())?;
    config.readable(id, crate::now_ms()).then(|| id.to_owned())
}

pub(crate) async fn page(
    State(ui): State<Ui>,
    Path(params): Path<HashMap<String, String>>,
    request: Request<Body>,
) -> Response {
    let Some(player) = ui.player else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    let mode = match params.get("mode").map(String::as_str) {
        None | Some("regular") => "regular",
        Some("pve") => "pve",
        Some("arena") => "arena",
        Some("pvp-season") => "seasonal",
        _ => return StatusCode::NOT_FOUND.into_response(),
    };
    let Some(aid) = params
        .get("aid")
        .and_then(|value| crate::config::player_id(value))
    else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let mut response = if request.method() == Method::HEAD {
        (
            [("content-type", "text/html; charset=utf-8")],
            Body::empty(),
        )
            .into_response()
    } else {
        let lang = language(request.headers());
        let return_to = request
            .uri()
            .path_and_query()
            .map(|value| value.as_str())
            .filter(|value| value.len() <= 2048)
            .unwrap_or("/")
            .to_owned();
        let package = format!("_rust/arena/{}", ui.hash);
        let (script, css) = player.bundle.paths("player");
        let initial = match mode {
            "seasonal" => json!({"mode":mode,"aid":aid.to_string(),"cycleId":player.player_cycle(aid,request.uri().query()).await}),
            "regular" => {
                let mut initial = json!({"mode":mode,"aid":aid.to_string()});
                if let Some(overview) = player.stored_regular_overview(aid).await {
                    initial["initialOverview"] = overview;
                }
                initial
            },
            _ => json!({"mode":mode,"aid":aid.to_string()}),
        }.to_string().replace('<',"\\u003c");
        leptos_axum::render_app_to_stream_with_context(
            || {},
            move || {
                tarkov_ui::app::player_document(
                    lang,
                    package.clone(),
                    return_to.clone(),
                    script.clone(),
                    css.clone(),
                    initial.clone(),
                )
            },
        )(request)
        .await
    };
    response
        .headers_mut()
        .insert("cache-control", HeaderValue::from_static("no-store"));
    response
        .headers_mut()
        .insert("vary", HeaderValue::from_static("Cookie, Accept-Language"));
    response
}

pub(crate) async fn asset(
    State(ui): State<Ui>,
    Path((version, name)): Path<(String, String)>,
    headers: HeaderMap,
) -> Response {
    ui.player.map_or_else(
        || StatusCode::NOT_FOUND.into_response(),
        |player| player.bundle.respond(&version, &headers, &name),
    )
}
