mod persistent;
mod pve_reads;

use crate::{
    arena::{MODES, PARSER_VERSION, normalize_zero, number},
    config,
    http::{self, App, Report, Timing},
};
use axum::{
    Router,
    extract::{RawQuery, State},
    http::HeaderMap,
    response::Response,
    routing::{any, get},
};
use serde_json::{Value, json};
use std::{sync::Arc, time::Instant};

#[derive(Clone)]
struct Dispatcher {
    app: Arc<App>,
    arena_enabled: bool,
    persistent: Option<Arc<persistent::Service>>,
}
pub fn router(
    app: Arc<App>,
    arena_enabled: bool,
    persistent_enabled: bool,
) -> Result<Router, reqwest::Error> {
    let persistent = if persistent_enabled {
        Some(Arc::new(persistent::Service::new(app.clone())?))
    } else {
        None
    };
    Ok(Router::new()
        .route(
            "/api/average/cohort",
            get(dispatch)
                .options(http::options)
                .fallback(http::method_not_allowed),
        )
        .route("/api/average/cohort/", any(http::trailing))
        .with_state(Dispatcher {
            app,
            arena_enabled,
            persistent,
        }))
}
async fn dispatch(
    State(state): State<Dispatcher>,
    RawQuery(raw): RawQuery,
    headers: HeaderMap,
) -> Response {
    let query = raw.as_deref().unwrap_or("");
    let mode = url::form_urlencoded::parse(query.as_bytes())
        .find(|(k, _)| k == "mode")
        .map(|(_, value)| value);
    if mode.as_deref() != Some("arena")
        && let Some(persistent) = state.persistent
    {
        return persistent::respond(persistent, query, &headers).await;
    }
    if !state.arena_enabled {
        return axum::response::IntoResponse::into_response(axum::http::StatusCode::NOT_FOUND);
    }
    cohort(State(state.app), RawQuery(raw), headers).await
}

pub fn valid_result(value: &Value, args: &Value) -> bool {
    value.is_null()
        || (value.is_object()
            && value["aid"].as_i64() == args[0].as_i64()
            && value["mode"].as_str() == args[1].as_str()
            && value["statistic"].as_str() == args[2].as_str())
}

pub(crate) async fn load(
    app: &App,
    aid: i64,
    mode: &str,
    statistic: &str,
    version: u64,
) -> Result<crate::cache::Loaded, crate::compute::Failure> {
    load_scheduled(
        app,
        aid,
        mode,
        statistic,
        version,
        crate::compute::QueueClass::Interactive,
    )
    .await
}

pub(crate) async fn load_scheduled(
    app: &App,
    aid: i64,
    mode: &str,
    statistic: &str,
    version: u64,
    class: crate::compute::QueueClass,
) -> Result<crate::cache::Loaded, crate::compute::Failure> {
    let key = format!("cohort:arena:{aid}:{mode}:{statistic}:{version}");
    // Match the durable cache key shared by both legacy Arena GET handlers.
    let fallback = json!([
        PARSER_VERSION,
        format!("cohort:arena:{aid}:{mode}:{statistic}:0")
    ])
    .to_string();
    let job = json!({"kind":"arena","args":[aid,mode,statistic]});
    app.cache
        .load_scheduled(key, fallback, job, crate::now_ms(), class)
        .await
}

async fn cohort(
    State(app): State<Arc<App>>,
    RawQuery(raw): RawQuery,
    headers: HeaderMap,
) -> Response {
    let mut timing = Timing::new("arena", &headers);
    let params = config::query(raw.as_deref().unwrap_or(""));
    let get = |key: &str| params.get(key).map(String::as_str);
    let invalid = Report {
        status: 400,
        outcome: "invalid",
        ..Report::default()
    };
    if get("mode") != Some("arena") {
        return timing.finish(
            &app,
            invalid,
            json!({"error":"Invalid game mode"}),
            false,
            None,
        );
    }
    let aid = get("aid")
        .and_then(number)
        .filter(|n| *n > 0.0 && *n <= 9_007_199_254_740_991.0 && n.fract() == 0.0)
        .map(|n| n as i64);
    let arena_mode = get("arenaMode").filter(|mode| *mode == "overall" || MODES.contains(mode));
    let identity = aid
        .zip(arena_mode)
        .filter(|_| {
            matches!(get("cycle").map(config::trim), Some("persistent"))
                || matches!(get("cycle"), None | Some(""))
        })
        .map(|(aid, mode)| {
            (
                aid,
                mode,
                json!({"aid":aid,"mode":"arena","cycleId":"persistent","arenaMode":mode}),
            )
        });
    let statistic = get("statistic").unwrap_or("trimmed_mean");
    let Some((aid, mode, identity)) = identity else {
        return timing.finish(
            &app,
            invalid,
            json!({"error":"Invalid Arena cohort query"}),
            false,
            None,
        );
    };
    if !["trimmed_mean", "median"].contains(&statistic)
        || get("period").is_some_and(|period| period != "all")
        || ["center", "excludeAid", "dimension"]
            .iter()
            .any(|key| params.contains_key(*key))
    {
        return timing.finish(
            &app,
            invalid,
            json!({"identity":identity,"percentiles":null,"error":"Invalid Arena cohort query"}),
            false,
            None,
        );
    }

    timing.aid = Some(aid);
    let version = app.storage.arena_version().await;
    let started = Instant::now();
    let loaded = load(&app, aid, mode, statistic, version).await;
    let report = Report {
        storage: Some("sqlite"),
        cohort_ms: Some(started.elapsed().as_millis() as u64),
        ..Report::default()
    };
    let unavailable = |error| json!({"identity":identity,"percentiles":null,"code":"comparison_unavailable","error":error});
    match loaded {
        Ok(info) => {
            let report = Report {
                cache: Some(info.cache),
                phases: info.phases,
                ..report
            };
            if info.value.is_null() {
                return timing.finish(
                    &app,
                    Report {
                        status: 503,
                        outcome: "unavailable",
                        ..report
                    },
                    unavailable("Arena comparison storage is unavailable"),
                    true,
                    None,
                );
            }
            let mut body = info.value.clone();
            normalize_zero(&mut body);
            body["identity"] = identity;
            body["gameMode"] = json!("arena");
            body["schemaVersion"] = json!(PARSER_VERSION);
            body["percentiles"] = Value::Null;
            timing.finish(
                &app,
                Report {
                    status: 200,
                    outcome: "success",
                    ..report
                },
                body,
                true,
                Some((info.stale, info.generated_at)),
            )
        }
        Err(error) => {
            eprintln!("Arena comparison cohort failed ({})", error.reason);
            timing.finish(
                &app,
                Report {
                    status: 503,
                    outcome: "error",
                    failure: Some(error.reason),
                    ..report
                },
                unavailable("Failed to compute Arena comparison cohort"),
                true,
                None,
            )
        }
    }
}
