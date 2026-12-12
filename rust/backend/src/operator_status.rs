use crate::{config, http};
use axum::{
    Json, Router,
    extract::{RawQuery, State},
    http::{HeaderMap, HeaderValue, StatusCode},
    response::{IntoResponse, Response},
    routing::{any, get},
};
use ring::hmac;
use rusqlite::{Connection, OpenFlags, OptionalExtension, Params, params, types::ValueRef};
use serde_json::{Map, Value, json};
use std::{
    env,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use tokio::sync::Semaphore;

const RUN: &str =
    "SELECT id,mode,cycle_id AS cycleId,owner,state,consecutive_errors AS consecutiveErrors,
 started_at AS startedAt,updated_at AS updatedAt,finished_at AS finishedAt
 FROM scan_runs WHERE mode='seasonal' AND cycle_id=?1 ORDER BY id DESC LIMIT 1";
const STALE: &str = "SELECT id,aid,kind,priority,state,available_at FROM scan_tasks
 WHERE mode='seasonal' AND cycle_id=?1 AND
 ((state='queued' AND available_at<=?2) OR (state='leased' AND leased_until<=?2))
 ORDER BY priority,available_at,id LIMIT 100";
const ERRORS: &str = "SELECT o.task_id,t.aid,t.kind,o.outcome,o.detail,o.created_at
 FROM scan_task_outcomes o JOIN scan_tasks t ON t.id=o.task_id
 WHERE t.mode='seasonal' AND t.cycle_id=?1 AND o.outcome IN ('rate_limited','upstream_error','schema_error')
 ORDER BY o.created_at DESC,o.id DESC LIMIT 100";
const BANS: &str = "SELECT id,aid,priority,state,available_at FROM scan_tasks
 WHERE mode='seasonal' AND cycle_id=?1 AND kind='ban_check' AND state IN ('queued','leased')
 ORDER BY priority,available_at,id LIMIT 100";
const COMMUNITY: &str = "SELECT t.id,t.aid,t.kind,t.priority,t.state,t.available_at
 FROM scan_tasks t LEFT JOIN scan_members m
 ON m.mode=t.mode AND m.cycle_id=t.cycle_id AND m.aid=t.aid AND m.active=1
 WHERE t.mode='seasonal' AND t.cycle_id=?1 AND m.aid IS NULL
 AND t.kind<>'ban_check' AND t.state IN ('queued','leased')
 ORDER BY t.priority,t.available_at,t.id LIMIT 100";
const PANEL: &str =
    "SELECT COUNT(*) FROM scan_members WHERE mode='seasonal' AND cycle_id=?1 AND active=1";
const CAPTURED: &str =
    "SELECT COUNT(DISTINCT s.aid) FROM progression_snapshots s JOIN scan_members m
 ON m.mode=s.mode AND m.cycle_id=s.cycle_id AND m.aid=s.aid AND m.active=1
 WHERE s.mode='seasonal' AND s.cycle_id=?1";
const PROGRESSION: &str = "SELECT COALESCE(SUM(CASE WHEN status='valid' AND pmc_raids>0 AND
 (tempo_score IS NULL OR form_score IS NULL OR score_sample_n IS NULL) THEN 1 ELSE 0 END),0), MAX(ended_at)
 FROM progression_intervals WHERE mode='seasonal' AND cycle_id=?1";
const MATERIALIZATION: &str = "SELECT generation,materialized_at FROM progression_materializations
 WHERE mode='seasonal' AND cycle_id=?1";

struct Operator {
    cfg: config::Config,
    expected: Option<hmac::Tag>,
    hmac: hmac::Key,
    db: PathBuf,
    reports: PathBuf,
    pending: Arc<Semaphore>,
}
impl Operator {
    fn new(cfg: config::Config) -> Arc<Self> {
        // Use the library's constant-time tag check for token equality;
        // the compared data are the exact bytes, never trimmed.
        let hmac = hmac::Key::new(hmac::HMAC_SHA256, b"tarkovstats.operator.bearer.v1");
        let expected = env::var("PROFILE_REFRESH_SECRET")
            .ok()
            .filter(|value| value.encode_utf16().count() >= 32)
            .map(|value| hmac::sign(&hmac, value.as_bytes()));
        let db = ["PROGRESSION_SQLITE_PATH", "PROGRESSION_DB_PATH"]
            .iter()
            .find_map(|name| env::var_os(name).filter(|path| !path.is_empty()))
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("/data/progression.db"));
        Arc::new(Self {
            cfg,
            expected,
            hmac,
            db,
            reports: env::var_os("REPORTS_SQLITE_PATH")
                .filter(|value| !value.is_empty())
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from("/data/community-reports.db")),
            pending: Arc::new(Semaphore::new(2)),
        })
    }

    fn authorized(&self, headers: &HeaderMap) -> bool {
        let candidate = headers
            .get("authorization")
            .and_then(|value| value.to_str().ok())
            .and_then(|text| text.strip_prefix("Bearer "));
        self.expected
            .as_ref()
            .zip(candidate)
            .is_some_and(|(tag, token)| {
                hmac::verify(&self.hmac, token.as_bytes(), tag.as_ref()).is_ok()
            })
    }
}

fn rows(db: &Connection, sql: &str, params: impl Params) -> rusqlite::Result<Vec<Value>> {
    let mut statement = db.prepare(sql)?;
    let names: Vec<_> = statement.column_names().map(str::to_owned).collect();
    statement
        .query_map(params, |row| {
            let mut item = Map::new();
            for (i, name) in names.iter().enumerate() {
                let value = match row.get_ref(i)? {
                    ValueRef::Null => Value::Null,
                    ValueRef::Integer(n) => json!(n),
                    ValueRef::Real(n) => json!(n),
                    ValueRef::Text(s) => json!(String::from_utf8_lossy(s)),
                    ValueRef::Blob(_) => return Err(rusqlite::Error::InvalidQuery),
                };
                item.insert(name.clone(), value);
            }
            Ok(Value::Object(item))
        })?
        .collect()
}

fn status(path: &Path, cycle: &str, now: i64) -> rusqlite::Result<Value> {
    let mut db = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    db.busy_timeout(Duration::from_millis(100))?;
    let tx = db.transaction()?;
    let run = rows(&tx, RUN, [cycle])?.pop();
    let stale = rows(&tx, STALE, params![cycle, now])?;
    let errors = rows(&tx, ERRORS, [cycle])?;
    let ban_queue = rows(&tx, BANS, [cycle])?;
    let community = rows(&tx, COMMUNITY, [cycle])?;
    let panel: i64 = tx.query_row(PANEL, [cycle], |row| row.get(0))?;
    let captured: i64 = tx.query_row(CAPTURED, [cycle], |row| row.get(0))?;
    let (intervals, last_interval): (i64, Option<i64>) =
        tx.query_row(PROGRESSION, [cycle], |row| Ok((row.get(0)?, row.get(1)?)))?;
    let materialization: Option<(i64, Option<i64>)> = tx
        .query_row(MATERIALIZATION, [cycle], |row| {
            Ok((row.get(0)?, row.get(1)?))
        })
        .optional()?;
    tx.commit()?;
    let (generation, materialized_at) = materialization.unwrap_or_default();
    Ok(json!({
        "run":run,
        "coverage":{"panel":panel,"captured":captured},
        "progression":{"unprocessedRaidIntervals":intervals,"lastIntervalAt":last_interval,
            "generation":generation,"materializedAt":materialized_at},
        "stale":stale,"community":community,"errors":errors,"banQueue":ban_queue,
    }))
}
fn respond(status: StatusCode, data: Value) -> Response {
    let mut response = (status, Json(data)).into_response();
    response
        .headers_mut()
        .insert("cache-control", HeaderValue::from_static("no-store"));
    response
        .headers_mut()
        .insert("referrer-policy", HeaderValue::from_static("no-referrer"));
    response
}
fn error(status: StatusCode, text: &'static str) -> Response {
    respond(status, json!({"error":text}))
}
fn unavailable() -> Response {
    error(
        StatusCode::SERVICE_UNAVAILABLE,
        "Operator status unavailable",
    )
}
async fn get_status(
    State(state): State<Arc<Operator>>,
    RawQuery(raw): RawQuery,
    headers: HeaderMap,
) -> Response {
    if !state.authorized(&headers) {
        return error(StatusCode::UNAUTHORIZED, "Unauthorized");
    }
    let now = crate::now_ms();
    let Some(active) = state
        .cfg
        .cycle
        .as_ref()
        .filter(|cycle| state.cfg.ready(cycle, now))
    else {
        return error(StatusCode::NOT_FOUND, "Seasonal scanner unavailable");
    };
    let query = config::query(raw.as_deref().unwrap_or_default());
    let Some(cycle) = query.get("cycleId").filter(|value| !value.is_empty()) else {
        return error(StatusCode::BAD_REQUEST, "cycleId is required");
    };
    if config::cycle(cycle).as_ref() != Some(cycle) {
        return error(StatusCode::BAD_REQUEST, "Invalid cycleId");
    }
    if cycle != active {
        return error(StatusCode::CONFLICT, "Seasonal cycle changed");
    }
    let Ok(permit) = state.pending.clone().try_acquire_owned() else {
        return unavailable();
    };
    let cycle = cycle.clone();
    let query = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        status(&state.db, &cycle, now)
    });
    let outcome = tokio::time::timeout(Duration::from_secs(3), query)
        .await
        .ok()
        .and_then(Result::ok)
        .and_then(Result::ok);
    outcome.map_or_else(unavailable, |value| respond(StatusCode::OK, value))
}
const REVIEWS: &str = "SELECT r.aid,COUNT(*) AS reportCount,
 MAX(r.created_at) AS lastReportedAt,
 (SELECT COUNT(*) FROM ban_review_votes WHERE aid=?1 AND verdict='yes') AS yesCount,
 (SELECT COUNT(*) FROM ban_review_votes WHERE aid=?1 AND verdict='no') AS noCount
 FROM suspect_reports r WHERE r.aid=?1 GROUP BY r.aid";

fn community_reviews(path: &Path, aid: i64) -> rusqlite::Result<Value> {
    let db = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    db.busy_timeout(Duration::from_millis(100))?;
    Ok(json!({"reviews": rows(&db, REVIEWS, [aid])?}))
}

async fn get_reviews(
    State(state): State<Arc<Operator>>,
    RawQuery(raw): RawQuery,
    headers: HeaderMap,
) -> Response {
    if !state.authorized(&headers) {
        return error(StatusCode::UNAUTHORIZED, "Unauthorized");
    }
    let query = config::query(raw.as_deref().unwrap_or_default());
    let Some(raw) = query.get("aid") else {
        return error(StatusCode::BAD_REQUEST, "aid is required");
    };
    let Some(aid) = config::player_id(raw) else {
        return error(StatusCode::BAD_REQUEST, "Invalid account ID");
    };
    let unavailable = || error(StatusCode::SERVICE_UNAVAILABLE, "Storage unavailable");
    let Ok(permit) = state.pending.clone().try_acquire_owned() else {
        return unavailable();
    };
    let work = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        community_reviews(&state.reports, aid)
    });
    let outcome = tokio::time::timeout(Duration::from_secs(3), work)
        .await
        .ok()
        .and_then(Result::ok)
        .and_then(Result::ok);
    outcome.map_or_else(unavailable, |value| respond(StatusCode::OK, value))
}

pub(crate) fn router(cfg: config::Config) -> Router {
    Router::new()
        .route(
            "/api/operator/seasonal/status",
            get(get_status)
                .options(http::options)
                .fallback(http::method_not_allowed),
        )
        .route("/api/operator/seasonal/status/", any(http::trailing))
        .route(
            "/api/operator/community-reviews",
            get(get_reviews)
                .options(http::options)
                .fallback(http::method_not_allowed),
        )
        .route("/api/operator/community-reviews/", any(http::trailing))
        .with_state(Operator::new(cfg))
}
