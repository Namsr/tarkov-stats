//! Narrow read-only hover card: public stored Arena snapshots and native averages.
pub(crate) mod persistent;
pub(crate) mod rating;
mod seasonal;
use super::{Scope, open, parse};
use crate::{
    arena::{ArenaQuery, Limiter, MODES},
    arena_cohort, config,
    http::{self, App},
};
use axum::{
    Json, Router,
    extract::{RawQuery, State},
    http::{HeaderMap, HeaderValue, StatusCode},
    response::{IntoResponse, Response},
    routing::{any, get},
};
use rusqlite::{Connection, OptionalExtension, Row, params, types::ValueRef};
use serde_json::{Value, json};
use std::{
    env,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::Semaphore;

const ROUTE: &str = "/api/leaderboard/preview";
const COUNTERS: [&str; 10] = [
    "games_count",
    "arena_wins",
    "arena_losses",
    "kills",
    "deaths",
    "assists",
    "headshots",
    "damage_dealt",
    "round_mvp_count",
    "match_mvp_count",
];
const METRICS: [(&str, u8, bool); 5] = [
    ("kd_ratio", 2, false),
    ("win_rate", 1, true),
    ("kills_per_match", 1, false),
    ("damage_per_match", 0, false),
    ("headshot_rate", 1, true),
];

pub(crate) struct Modes {
    arena: bool,
    seasonal: bool,
    persistent: bool,
}

impl Modes {
    /// A complete native site owns its leaderboard's card API. API-only pilots
    /// remain opt-in, and an explicit per-mode override still takes precedence.
    pub(crate) fn from_env(native_leaderboard: bool) -> Self {
        let enabled = |name| match env::var_os(name) {
            Some(value) => value == "true",
            None => native_leaderboard,
        };
        Self {
            arena: enabled("RUST_ARENA_LEADERBOARD_PREVIEW_API_ENABLED"),
            seasonal: enabled("RUST_SEASONAL_LEADERBOARD_PREVIEW_API_ENABLED"),
            persistent: enabled("RUST_PERSISTENT_LEADERBOARD_PREVIEW_API_ENABLED"),
        }
    }

    pub(crate) fn any(&self) -> bool {
        self.arena || self.seasonal || self.persistent
    }
}

struct Service {
    app: Arc<App>,
    header: String,
    limiter: Mutex<Limiter>,
    pending: Arc<Semaphore>,
    modes: Modes,
}
pub(crate) fn router(app: Arc<App>, modes: Modes) -> Router {
    Router::new()
        .route(
            ROUTE,
            get(preview)
                .options(http::options)
                .fallback(http::method_not_allowed),
        )
        .route("/api/leaderboard/preview/", any(http::trailing))
        .with_state(Arc::new(Service {
            app,
            header: config::trusted_ip_header(env::var("TRUSTED_IP_HEADER").ok().as_deref()),
            limiter: Mutex::default(),
            pending: Arc::new(Semaphore::new(4)),
            modes,
        }))
}

fn respond(status: StatusCode, body: Value, cache: Option<&'static str>) -> Response {
    let mut response = (status, Json(body)).into_response();
    if let Some(cache) = cache {
        response
            .headers_mut()
            .insert("cache-control", HeaderValue::from_static(cache));
    }
    response
}
fn denied(status: StatusCode, key: &str) -> Response {
    respond(status, json!({"error":key}), Some("no-store"))
}

struct Profile {
    nickname: String,
    updated_at: Option<f64>,
    hours: Option<f64>,
    best_arp: Option<f64>,
    counters: [Option<f64>; 10],
    metrics: [Option<f64>; 5],
}

fn raw_number(row: &Row<'_>, column: usize) -> Option<f64> {
    match row.get_ref(column).ok()? {
        ValueRef::Real(n) => Some(n),
        ValueRef::Integer(n) => Some(n as f64),
        _ => None,
    }
    .filter(|n| n.is_finite())
}
fn number(row: &Row<'_>, column: usize) -> Option<f64> {
    raw_number(row, column).filter(|n| *n >= 0.)
}

fn excluded(db: &Connection, aid: i64) -> rusqlite::Result<bool> {
    db.query_row(
        "SELECT EXISTS(SELECT 1 FROM players_db.excluded_players WHERE aid=?1)",
        [aid],
        |r| r.get(0),
    )
}
fn profile(scope: &Scope, mode: &str, aid: i64) -> rusqlite::Result<Option<Profile>> {
    let Ok(db) = open(scope) else {
        return Ok(None);
    };
    let tx = db.unchecked_transaction()?;
    if excluded(&tx, aid)? {
        return Ok(None);
    }
    let n: i64 = tx.query_row(
        "SELECT COUNT(DISTINCT arena_mode) FROM players_db.arena_mode_stats WHERE aid=?1
      AND arena_mode IN ('overall','teamFight','lastHero','checkpoint','blastGang','shootOutDuo')",
        [aid],
        |r| r.get(0),
    )?;
    if n != 6 {
        return Ok(None);
    }
    let columns = tx
        .prepare("PRAGMA players_db.table_info(arena_mode_stats)")?
        .query_map([], |r| r.get::<_, String>(1))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let projection = |alias: &str, name: &str| {
        if columns.iter().any(|c| c == name) {
            format!("{alias}.{name}")
        } else {
            "NULL".into()
        }
    };
    let stats = COUNTERS
        .into_iter()
        .chain(METRICS.map(|(key, _, _)| key))
        .map(|key| projection("m", key))
        .collect::<Vec<_>>()
        .join(",");
    tx.query_row(
        &format!(
            "SELECT p.nickname,{},{},{},{stats}
          FROM players_db.arena_mode_stats a
          JOIN players_db.arena_mode_stats m ON m.aid=a.aid AND m.arena_mode=?2
          LEFT JOIN players_db.mode_players p ON p.mode='arena' AND p.aid=a.aid
          WHERE a.aid=?1 AND a.arena_mode='overall'",
            projection("a", "upstream_version"),
            projection("a", "hours"),
            projection("a", "best_arp")
        ),
        params![aid, mode],
        |row| {
            Ok(Profile {
                nickname: row
                    .get::<_, Option<String>>(0)
                    .ok()
                    .flatten()
                    .filter(|s| !s.is_empty())
                    .unwrap_or("Unknown".into()),
                updated_at: Some(raw_number(row, 1).unwrap_or(0.)).filter(|n| *n >= 0.),
                hours: number(row, 2),
                best_arp: number(row, 3),
                counters: std::array::from_fn(|i| number(row, 4 + i)),
                metrics: std::array::from_fn(|i| number(row, 4 + COUNTERS.len() + i)),
            })
        },
    )
    .optional()
}

async fn metrics(app: &App, mode: &str, aid: i64) -> Result<Value, crate::compute::Failure> {
    let version = app.storage.arena_version().await;
    let loaded = arena_cohort::load(app, aid, mode, "trimmed_mean", version).await?;
    if loaded.value["reason"] == "insufficient_cohort" {
        let population = ArenaQuery {
            mode: mode.into(),
            statistic: "trimmed_mean".into(),
            dimension: "matches".into(),
            metric: "players".into(),
            ranges: [None; 4],
            publication_only: false,
        };
        let result = app
            .cache
            .load(
                population.cache_key(version),
                population.fallback_key(),
                json!({
                    "kind":"arena_population","args":[population.input()],
                }),
                crate::now_ms(),
            )
            .await?;
        if result.value["sampleN"].as_f64().is_some_and(|n| n >= 20.) {
            return Ok(result.value["metrics"].clone());
        }
    }
    Ok(if loaded.value["quality"] == "sufficient" {
        loaded.value["metrics"].clone()
    } else {
        Value::Null
    })
}

async fn preview(
    State(state): State<Arc<Service>>,
    RawQuery(raw): RawQuery,
    headers: HeaderMap,
) -> Response {
    let q = config::query(raw.as_deref().unwrap_or(""));
    let value = |key| q.get(key).map(String::as_str);
    let invalid = || {
        respond(
            StatusCode::BAD_REQUEST,
            json!({"error":"invalid_preview_request"}),
            None,
        )
    };
    let Some(aid) = value("aid").and_then(config::player_id) else {
        return invalid();
    };
    let Some(mode) =
        value("mode").filter(|m| ["arena", "regular", "pve", "pvp-season"].contains(m))
    else {
        return invalid();
    };
    let arena_mode = value("arenaMode").unwrap_or("blastGang");
    if (mode == "arena" && !MODES.contains(&arena_mode))
        || (mode != "arena" && value("arenaMode").is_some())
        || (mode != "pvp-season" && value("cycle").is_some())
    {
        return invalid();
    }
    if mode == "pvp-season"
        && state
            .app
            .config
            .leaderboard_cycle()
            .zip(value("cycle"))
            .is_none_or(|(a, b)| a != b)
    {
        return invalid();
    }
    let cycle = value("cycle").filter(|_| mode == "pvp-season");
    if (mode == "arena" && !state.modes.arena)
        || (mode == "pvp-season" && !state.modes.seasonal)
        || (matches!(mode, "regular" | "pve") && !state.modes.persistent)
    {
        // An explicitly disabled mode must not fall through to a different runtime.
        return denied(StatusCode::SERVICE_UNAVAILABLE, "preview_unavailable");
    }
    let scope_query = match (mode, cycle) {
        ("arena", _) => format!("mode=arena&arenaMode={arena_mode}"),
        ("pvp-season", Some(cycle)) => format!("mode=pvp-season&cycle={cycle}"),
        _ => format!("mode={mode}"),
    };
    let Ok((scope, _, _, _)) = parse(&scope_query, &state.app.config) else {
        return invalid();
    };
    let ip = headers
        .get(&state.header)
        .and_then(|v| v.to_str().ok())
        .map(config::trim)
        .filter(|s| !s.is_empty() && s.len() <= 128)
        .unwrap_or("unknown");
    if !state
        .limiter
        .lock()
        .is_ok_and(|mut limiter| limiter.allow_max(ip, crate::now_ms(), 30))
    {
        return denied(StatusCode::TOO_MANY_REQUESTS, "preview_rate_limited");
    }
    if env::var("LEADERBOARD_ENABLED").as_deref() == Ok("false")
        || env::var("SQLITE_PATH").map_or(true, |s| s.is_empty())
    {
        return denied(StatusCode::NOT_FOUND, "preview_unavailable");
    }
    let Ok(permit) = state.pending.clone().try_acquire_owned() else {
        return denied(StatusCode::SERVICE_UNAVAILABLE, "preview_unavailable");
    };
    if let Some(cycle) = cycle {
        let path = cycle.to_owned();
        let work = tokio::task::spawn_blocking(move || {
            let _hold = permit;
            seasonal::profile(&scope, &path, aid)
        });
        let profile = match tokio::time::timeout(Duration::from_secs(3), work).await {
            Ok(Ok(Ok(Some(profile)))) => profile,
            Ok(Ok(Ok(None))) => return denied(StatusCode::NOT_FOUND, "preview_unavailable"),
            _ => return denied(StatusCode::SERVICE_UNAVAILABLE, "preview_unavailable"),
        };
        let Ok(averages) = seasonal::metrics(&state.app, cycle, aid).await else {
            return denied(StatusCode::SERVICE_UNAVAILABLE, "preview_unavailable");
        };
        return respond(
            StatusCode::OK,
            seasonal::render(aid, cycle, &profile, &averages),
            Some("private, max-age=60"),
        );
    }
    if mode != "arena" {
        let mode_to_read = mode.to_owned();
        let work = tokio::task::spawn_blocking(move || {
            let _hold = permit;
            persistent::profile(&scope, &mode_to_read, aid)
        });
        let profile = match tokio::time::timeout(Duration::from_secs(3), work).await {
            Ok(Ok(Ok(Some(profile)))) => profile,
            Ok(Ok(Ok(None))) => return denied(StatusCode::NOT_FOUND, "preview_unavailable"),
            _ => return denied(StatusCode::SERVICE_UNAVAILABLE, "preview_unavailable"),
        };
        let Ok(averages) = persistent::metrics(&state.app, mode, aid, &profile).await else {
            return denied(StatusCode::SERVICE_UNAVAILABLE, "preview_unavailable");
        };
        return respond(
            StatusCode::OK,
            persistent::render(aid, mode, None, &profile, &averages),
            Some("private, max-age=60"),
        );
    }
    let mode = arena_mode.to_owned();
    let work = tokio::task::spawn_blocking(move || {
        let _hold = permit;
        profile(&scope, &mode, aid)
    });
    let profile = match tokio::time::timeout(Duration::from_secs(3), work).await {
        Ok(Ok(Ok(Some(profile)))) => profile,
        Ok(Ok(Ok(None))) => return denied(StatusCode::NOT_FOUND, "preview_unavailable"),
        _ => return denied(StatusCode::SERVICE_UNAVAILABLE, "preview_unavailable"),
    };
    let Ok(average) = metrics(&state.app, arena_mode, aid).await else {
        return denied(StatusCode::SERVICE_UNAVAILABLE, "preview_unavailable");
    };
    let mut metrics = METRICS
        .iter()
        .zip(profile.metrics)
        .map(|(&(key, digits, percent), value)| {
            let item = &average[key];
            let avg = item["count"]
                .as_f64()
                .filter(|n| *n >= 20.)
                .and_then(|_| item["value"].as_f64().filter(|n| *n >= 0.));
            json!({"label":format!("arena.metric.{key}"),"value":value,"average":avg,
            "digits":digits,"percent":percent})
        })
        .collect::<Vec<_>>();
    let (rating, note) = rating::rate(profile.counters, arena_mode);
    metrics.push(
        json!({"label":"arena.tsr.title","value":rating,"average":null,"digits":2,"note":note}),
    );
    let totals = [("kills", 3), ("deaths", 4), ("wins", 1), ("losses", 2)].map(
        |(key, i)| json!({"label":format!("arena.counter.{key}"),"value":profile.counters[i]}),
    );
    respond(
        StatusCode::OK,
        json!({
            "mode":"arena","cycleId":null,"arenaMode":arena_mode,"aid":aid,"nickname":profile.nickname,
            "side":null,"level":null,"prestige":null,"updatedAt":profile.updated_at,
            "hours":profile.hours,"raids":profile.counters[0],"bestArp":profile.best_arp,"metrics":metrics,"totals":totals,
        }),
        Some("private, max-age=60"),
    )
}
