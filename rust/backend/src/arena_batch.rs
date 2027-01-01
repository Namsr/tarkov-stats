//! Arena mode bars: at most five lookups, sharing one population generation
//! and the exact durable keys used by the single-player / population handlers.
use crate::{
    arena::{ArenaQuery, METRICS, MODES, PARSER_VERSION, normalize_zero, number},
    arena_cohort, config,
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
use tokio::task::JoinSet;

// Keep one job running and one ready without filling five of the eight
// shared worker slots from a single profile. Refill on each completion.
const BATCH_IN_FLIGHT: usize = 2;

pub fn router(app: Arc<App>, publications: bool) -> Router {
    Router::new()
        .route(
            "/api/average/cohort/batch",
            get(batch)
                .options(http::options)
                .fallback(http::method_not_allowed),
        )
        .route("/api/average/cohort/batch/", any(http::trailing))
        .with_state((app, publications))
}

fn modes(raw: Option<&str>) -> Option<Vec<&'static str>> {
    let Some(raw) = raw else {
        return Some(MODES.to_vec());
    };
    let mut result = Vec::new();
    for mode in raw.split(',').map(config::trim).filter(|m| !m.is_empty()) {
        let known = MODES.into_iter().find(|m| *m == mode)?;
        if result.contains(&known) {
            return None;
        }
        result.push(known);
    }
    (!result.is_empty()).then_some(result)
}

fn count(value: &Value) -> Option<u64> {
    value
        .as_f64()
        .filter(|n| (0.0..=9_007_199_254_740_991.0).contains(n) && n.fract() == 0.0)
        .map(|n| n as u64)
}

fn average_matches(item: &Value) -> Value {
    let value = item["value"].as_f64().filter(|n| *n >= 0.0);
    let count = count(&item["count"]).unwrap_or(0);
    if value.is_none() && count == 0 {
        return Value::Null;
    }
    let reason = if value.is_some() && count >= 20 {
        None
    } else if count == 0 {
        Some("no_valid_values")
    } else {
        Some("insufficient_values")
    };
    json!({"value":value,"count":count,"reason":reason})
}

// Mirrors toArenaPopulationCohort: do not require newer, unrelated fields
// (coverage, total, population), and never use a filtered or foreign payload.
fn population_cohort(raw: &Value, query: &ArenaQuery, aid: i64) -> Option<Value> {
    if raw.get("mode").is_some_and(|v| v != "arena")
        || raw
            .get("schemaVersion")
            .is_some_and(|v| count(v) != Some(PARSER_VERSION))
    {
        return None;
    }
    let avg = [
        &raw["arenaAverage"],
        &raw["average"],
        &raw["result"],
        &raw["data"],
        raw,
    ]
    .into_iter()
    .find(|v| v["metrics"].is_object() && v["buckets"].is_array() && v.get("sampleN").is_some())?;
    let input = query.input();
    if !input
        .as_object()?
        .iter()
        .all(|(k, v)| avg["filterIdentity"].get(k) == Some(v))
    {
        return None;
    }
    let n = count(&avg["sampleN"])?;
    for key in METRICS {
        let item = &avg["metrics"][key];
        count(&item["count"])?;
        let value = item.get("value")?;
        let reason = item.get("reason")?;
        if !(value.is_null() || value.is_number())
            || !(reason.is_null()
                || matches!(
                    reason.as_str(),
                    Some("no_valid_values" | "insufficient_values")
                ))
        {
            return None;
        }
    }
    Some(json!({
        "aid": aid, "mode":query.mode, "strategy":"population", "statistic":query.statistic,
        "target":{"hours":null,"matches":null}, "percent":30,
        "bounds":{"hours":{"min":null,"max":null},"matches":{"min":10,"max":null}},
        "sampleN":n,"required":20,"quality":if n>=20 {"sufficient"} else {"unavailable"},
        "reason":if n>=20 {None} else {Some("insufficient_cohort")},
        "metrics":avg["metrics"],"averageMatches":average_matches(&avg["averageMatches"])
    }))
}

async fn comparison(
    app: &App,
    aid: i64,
    mode: &str,
    statistic: &str,
    version: u64,
    publications: bool,
    needs_matches: bool,
) -> Option<crate::cache::Loaded> {
    let mut result = arena_cohort::load_scheduled(
        app,
        aid,
        mode,
        statistic,
        version,
        crate::compute::QueueClass::ArenaBatch,
    )
    .await
    .ok()?;
    let target = &result.value;
    if target["reason"] != "insufficient_cohort"
        || (target["quality"] == "sufficient"
            && count(&target["sampleN"]).unwrap_or(0)
                >= count(&target["required"]).unwrap_or(20).max(20))
    {
        return Some(result);
    }
    let query = ArenaQuery {
        mode: mode.into(),
        statistic: statistic.into(),
        dimension: "matches".into(),
        metric: "players".into(),
        ranges: [None; 4],
        publication_only: false,
    };
    if publications
        && let Some(p) = app
            .storage
            .publication(format!("standard:{mode}:{statistic}"), crate::now_ms())
            .await
        && let Some(cohort) = population_cohort(&p.payload, &query, aid)
        && cohort["quality"] == "sufficient"
        && (!needs_matches
            || (cohort["averageMatches"]["value"].is_number()
                && count(&cohort["averageMatches"]["count"]).unwrap_or(0) >= 20))
    {
        result.value = cohort;
        result.stale |= p.stale;
        result.generated_at = result.generated_at.min(p.generated_at);
        return Some(result);
    }
    // A population failure must not discard the original sparse comparison.
    let job = json!({"kind":"arena_population","args":[query.input()]});
    if let Ok(p) = app
        .cache
        .load_scheduled(
            query.cache_key(version),
            query.fallback_key(),
            job,
            crate::now_ms(),
            crate::compute::QueueClass::ArenaBatch,
        )
        .await
    {
        result.stale |= p.stale;
        result.generated_at = result.generated_at.min(p.generated_at);
        if let Some(cohort) = population_cohort(&p.value, &query, aid) {
            result.value = cohort;
        }
    }
    Some(result)
}

async fn batch(
    State((app, publications)): State<(Arc<App>, bool)>,
    RawQuery(raw): RawQuery,
    headers: HeaderMap,
) -> Response {
    let mut timing = Timing::new("arena", &headers);
    let params = config::query(raw.as_deref().unwrap_or(""));
    let get = |key: &str| params.get(key).map(String::as_str);
    let invalid = |message: &str| {
        timing.finish(
            &app,
            Report {
                status: 400,
                outcome: "invalid",
                ..Default::default()
            },
            json!({"error":message}),
            false,
            None,
        )
    };
    if get("mode") != Some("arena") {
        return invalid("Invalid game mode");
    }
    let aid = get("aid")
        .and_then(number)
        .filter(|n| *n > 0.0 && *n <= 9_007_199_254_740_991.0 && n.fract() == 0.0)
        .map(|n| n as i64);
    let purpose = get("purpose").unwrap_or("comparison");
    let statistic = match get("statistic") {
        None | Some("trimmed_mean") => "trimmed_mean",
        Some("median") => "median",
        _ => return invalid("Invalid Arena baselines query"),
    };
    let Some((aid, modes)) = aid
        .zip(modes(get("arenaModes")))
        .filter(|_| matches!(purpose, "comparison" | "matches"))
    else {
        return invalid("Invalid Arena baselines query");
    };
    timing.aid = Some(aid);
    let version = app.storage.arena_version().await;
    let started = Instant::now();
    let mut pending = JoinSet::new();
    let needs_matches = purpose == "matches";
    let deadline = tokio::time::Instant::from_std(started) + app.cache.response_timeout();
    let mut remaining = modes.iter().copied();
    let mut cohorts = json!({});
    let mut stale = false;
    let mut generated_at = f64::INFINITY;
    loop {
        while pending.len() < BATCH_IN_FLIGHT && tokio::time::Instant::now() < deadline {
            let Some(mode) = remaining.next() else {
                break;
            };
            let app = app.clone();
            pending.spawn(async move {
                (
                    mode,
                    comparison(
                        &app,
                        aid,
                        mode,
                        statistic,
                        version,
                        publications,
                        needs_matches,
                    )
                    .await,
                )
            });
        }
        let Ok(Some(completed)) = tokio::time::timeout_at(deadline, pending.join_next()).await
        else {
            break;
        };
        if let Ok((mode, Some(mut loaded))) = completed {
            normalize_zero(&mut loaded.value);
            cohorts[mode] = loaded.value;
            stale |= loaded.stale;
            generated_at = generated_at.min(loaded.generated_at);
        }
    }
    let mut unavailable = Vec::new();
    for &mode in &modes {
        if cohorts[mode].is_null() {
            cohorts[mode] = Value::Null;
            unavailable.push(mode);
        }
    }
    let report = Report {
        storage: Some("sqlite"),
        cohort_ms: Some(started.elapsed().as_millis() as u64),
        ..Default::default()
    };
    if unavailable.len() == modes.len() {
        return timing.finish(
            &app,
            Report {
                status: 503,
                outcome: "unavailable",
                ..report
            },
            json!({
                "identity": {"aid": aid, "mode": "arena", "cycleId": "persistent"},
                "code": "comparison_unavailable",
                "error": "Arena comparison storage is unavailable"
            }),
            true,
            None,
        );
    }
    let metadata = (
        stale || !unavailable.is_empty(),
        generated_at.min(crate::now_ms() as f64),
    );
    timing.finish(
        &app,
        Report {
            status: 200,
            outcome: "success",
            ..report
        },
        json!({
            "gameMode":"arena","schemaVersion":PARSER_VERSION,"aid":aid,"statistic":statistic,
            "purpose":purpose,"cohorts":cohorts,"unavailable":unavailable
        }),
        true,
        Some(metadata),
    )
}
