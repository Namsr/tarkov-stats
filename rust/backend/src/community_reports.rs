use crate::{
    arena::Limiter,
    auth_callback::{cookie, signing_key},
    auth_me::verify,
    config, http,
    progression_timeline::stats_json,
};
use axum::{
    Json, Router,
    body::to_bytes,
    extract::{Request, State},
    http::{HeaderValue, Method, StatusCode},
    response::{IntoResponse, Response},
    routing::{any, get},
};
use ring::hmac;
use rusqlite::{Connection, OpenFlags, OptionalExtension, TransactionBehavior, params};
use serde_json::{Value, json};
use std::{
    env,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::sync::Semaphore;

pub(crate) const SCHEMA: &str = include_str!("community_reports.sql");
const COUNTERS: &[&str] = &[
    "experience",
    "hoursPlayed",
    "totalRaids",
    "pmcRaids",
    "scavRaids",
    "survivedRaids",
    "deaths",
    "pmcDeaths",
    "totalKills",
    "killedPmc",
    "runThrough",
    "achievementsCount",
    "pmcSurvived",
    "pmcKills",
];
const MAX_STORED: usize = 12 * 1024 * 1024;

struct Reports {
    path: PathBuf,
    profiles: PathBuf,
    progression: PathBuf,
    key: Option<hmac::Key>,
    config: config::Config,
    trusted: String,
    read_rate: Mutex<Limiter>,
    write_rate: Mutex<Limiter>,
    pending: Arc<Semaphore>,
}
struct Identity {
    aid: i64,
    mode: &'static str,
    cycle: String,
}
enum Operation {
    Read(i64),
    Add(Identity),
    Remove(i64),
}

fn path(names: &[&str], default: &str) -> PathBuf {
    names
        .iter()
        .find_map(|name| env::var_os(name).filter(|path| !path.is_empty()))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(default))
}
pub(crate) fn aid(value: &Value) -> Option<i64> {
    if let Some(raw) = value.as_str() {
        return config::player_id(raw);
    }
    value
        .as_f64()
        .filter(|n| n.fract() == 0.0 && (1.0..1_000_000_000_000_000.0).contains(n))
        .map(|n| n as i64)
}
fn identity(value: &Value) -> Option<Identity> {
    let source = value.as_object()?;
    if source.len() != 3 || !source.contains_key("cycle") {
        return None;
    }
    let aid = aid(value.get("aid")?)?;
    let mode = match value["mode"].as_str()? {
        "regular" => "regular",
        "pve" => "pve",
        "arena" => "arena",
        "seasonal" => "seasonal",
        _ => return None,
    };
    let cycle = match &value["cycle"] {
        Value::Null => "persistent".to_owned(),
        Value::String(raw) if raw.is_empty() => "persistent".to_owned(),
        Value::String(raw) => config::cycle(raw)?,
        _ => return None,
    };
    if (mode == "seasonal") == (cycle == "persistent") {
        return None;
    }
    Some(Identity { aid, mode, cycle })
}
async fn parse(request: Request) -> std::result::Result<Operation, &'static str> {
    let method = request.method().clone();
    if matches!(method, Method::GET | Method::HEAD) {
        let q = config::query(request.uri().query().unwrap_or_default());
        return q
            .get("aid")
            .and_then(|value| config::player_id(value))
            .map(Operation::Read)
            .ok_or("Invalid account ID");
    }
    let invalid = if method == Method::POST {
        "Invalid report identity"
    } else {
        "Invalid account ID"
    };
    let bytes = tokio::time::timeout(Duration::from_secs(2), to_bytes(request.into_body(), 8192))
        .await
        .ok()
        .and_then(Result::ok)
        .ok_or(invalid)?;
    let value: Value =
        serde_json::from_slice(bytes.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(&bytes))
            .map_err(|_| invalid)?;
    if method == Method::POST {
        identity(&value).map(Operation::Add).ok_or(invalid)
    } else {
        value
            .as_object()
            .filter(|map| map.len() == 1)
            .and_then(|map| map.get("aid"))
            .and_then(aid)
            .map(Operation::Remove)
            .ok_or(invalid)
    }
}
pub(crate) fn open(path: &Path, write: bool, create: bool) -> rusqlite::Result<Connection> {
    let access = if write {
        OpenFlags::SQLITE_OPEN_READ_WRITE
    } else {
        OpenFlags::SQLITE_OPEN_READ_ONLY
    };
    let create = if create {
        OpenFlags::SQLITE_OPEN_CREATE
    } else {
        OpenFlags::empty()
    };
    let db = Connection::open_with_flags(path, access | create | OpenFlags::SQLITE_OPEN_NO_MUTEX)?;
    db.busy_timeout(Duration::from_millis(100))?;
    Ok(db)
}
fn profile(state: &Reports, id: &Identity, now: i64) -> rusqlite::Result<bool> {
    if id.mode == "seasonal" {
        if !state.config.ready(&id.cycle, now) {
            return Ok(false);
        }
        let Ok(db) = open(&state.progression, false, false) else {
            return Ok(false);
        };
        return db.query_row("SELECT EXISTS(SELECT 1 FROM progression_snapshots WHERE mode='seasonal' AND cycle_id=?1 AND aid=?2)",
            params![id.cycle,id.aid],|row|row.get(0));
    }
    if id.mode == "regular" {
        let Ok(db) = open(&state.progression, false, false) else {
            return Ok(false);
        };
        let deadline = Instant::now() + Duration::from_millis(200);
        let mut query=db.prepare("SELECT CASE WHEN length(CAST(stats_json AS BLOB))<=12582912 THEN stats_json END,
         CASE WHEN length(CAST(achievements AS BLOB))<=65536 THEN achievements END FROM progression_snapshots
         WHERE mode='regular' AND cycle_id='persistent' AND aid=?1 ORDER BY profile_updated_at DESC")?;
        let mut rows = query.query([id.aid])?;
        while let Some(row) = rows.next()? {
            if Instant::now() >= deadline {
                return Err(rusqlite::Error::InvalidQuery);
            }
            let raw: Option<String> = row.get(0)?;
            let Some(stats) = raw.as_deref().and_then(stats_json::decode) else {
                continue;
            };
            let achievements: Option<String> = row.get(1)?;
            if achievements
                .as_deref()
                .and_then(|raw| serde_json::from_str::<Vec<String>>(raw).ok())
                .is_none()
                || COUNTERS.iter().any(|key| {
                    stats
                        .get(*key)
                        .is_some_and(|v| !v.is_null() && !v.as_f64().is_some_and(|n| n >= 0.0))
                })
            {
                continue;
            }
            return Ok(true);
        }
        return Ok(false);
    }
    let Ok(db) = open(&state.profiles, false, false) else {
        return Ok(false);
    };
    let sql = if id.mode == "pve" {
        "SELECT CASE WHEN length(CAST(stats_json AS BLOB))<=12582912 THEN stats_json END,
         CASE WHEN achievements IS NULL OR length(CAST(achievements AS BLOB))<=12582912 THEN achievements ELSE '?' END FROM pve_players WHERE aid=?1"
    } else {
        "SELECT CASE WHEN length(CAST(stats_json AS BLOB))<=12582912 THEN stats_json END,
         CASE WHEN achievements IS NULL OR length(CAST(achievements AS BLOB))<=12582912 THEN achievements ELSE '?' END FROM arena_players WHERE aid=?1"
    };
    let row: Option<(Option<String>, Option<String>)> = db
        .query_row(sql, [id.aid], |r| Ok((r.get(0)?, r.get(1)?)))
        .optional()?;
    Ok(row.is_some_and(|(raw, achievements)| {
        safe_json(achievements.as_deref().unwrap_or("[]"))
            && raw
                .as_deref()
                .and_then(stats_json::decode)
                .is_some_and(|data| data.get("nickname").and_then(Value::as_str).is_some())
    }))
}
fn safe_json(raw: &str) -> bool {
    raw.len() <= MAX_STORED && serde_json::from_str::<Value>(raw).is_ok()
}
fn response(status: StatusCode, data: Value) -> Response {
    let mut res = (status, Json(data)).into_response();
    res.headers_mut()
        .insert("cache-control", HeaderValue::from_static("no-store"));
    res
}
fn error(status: StatusCode, message: &'static str) -> Response {
    response(status, json!({"error":message}))
}
fn unavailable() -> Response {
    error(StatusCode::SERVICE_UNAVAILABLE, "Storage unavailable")
}

fn work(
    state: &Reports,
    operation: Operation,
    sub: Option<String>,
    now: i64,
) -> rusqlite::Result<Response> {
    if let Operation::Read(aid) = operation {
        let db = open(&state.path, false, false)?;
        let (count, reported): (i64, bool) = db.query_row(
            "SELECT COUNT(*),EXISTS(SELECT 1 FROM suspect_reports WHERE aid=?1 AND user_sub=?2)
            FROM suspect_reports WHERE aid=?1",
            params![aid, sub],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        return Ok(response(
            StatusCode::OK,
            json!({"count":count,"reportedByMe":reported}),
        ));
    }
    let Some(sub) = sub else {
        return Ok(error(StatusCode::UNAUTHORIZED, "Unauthorized"));
    };
    if let Operation::Add(identity) = operation {
        if !profile(state, &identity, now)? {
            return Ok(error(StatusCode::NOT_FOUND, "Profile not found"));
        }
        let mut db = open(&state.path, true, true)?;
        let ready:bool=db.query_row("SELECT COUNT(*)=2 FROM sqlite_schema WHERE type='table' AND name IN ('suspect_reports','ban_review_votes')",
            [],|r|r.get(0))?;
        if !ready {
            db.execute_batch(SCHEMA)?;
        }
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let changed=tx.execute("INSERT OR IGNORE INTO suspect_reports(user_sub,aid,mode,cycle_id,created_at) VALUES(?1,?2,?3,?4,?5)",
            params![sub,identity.aid,identity.mode,identity.cycle,now])?;
        let count: i64 = tx.query_row(
            "SELECT COUNT(*) FROM suspect_reports WHERE aid=?1",
            [identity.aid],
            |r| r.get(0),
        )?;
        tx.commit()?;
        return Ok(response(
            StatusCode::OK,
            json!({"already":changed==0,"count":count}),
        ));
    }
    if let Operation::Remove(aid) = operation {
        let mut db = open(&state.path, true, false)?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            "DELETE FROM suspect_reports WHERE user_sub=?1 AND aid=?2",
            params![sub, aid],
        )?;
        let count: i64 = tx.query_row(
            "SELECT COUNT(*) FROM suspect_reports WHERE aid=?1",
            [aid],
            |r| r.get(0),
        )?;
        tx.commit()?;
        return Ok(response(StatusCode::OK, json!({"count":count})));
    }
    Ok(unavailable())
}
async fn route(State(state): State<Arc<Reports>>, request: Request) -> Response {
    let now = crate::now_ms();
    let ip = request
        .headers()
        .get(&state.trusted)
        .and_then(|header| header.to_str().ok())
        .map(config::trim)
        .filter(|value| !value.is_empty() && value.len() <= 128)
        .unwrap_or("unknown");
    let reading = matches!(*request.method(), Method::GET | Method::HEAD);
    let allowed = if reading {
        state.read_rate.lock().unwrap().allow_max(ip, now, 60)
    } else {
        state.write_rate.lock().unwrap().allow_max(ip, now, 30)
    };
    if !allowed {
        return error(StatusCode::TOO_MANY_REQUESTS, "Rate limit exceeded");
    }
    let sub = state.key.as_ref().and_then(|key| {
        let token = cookie(request.headers(), "session")?;
        verify(key, &token, now / 1000).map(|user| user.sub)
    });
    if !reading && sub.is_none() {
        return error(StatusCode::UNAUTHORIZED, "Unauthorized");
    }
    let operation = match parse(request).await {
        Ok(value) => value,
        Err(message) => return error(StatusCode::BAD_REQUEST, message),
    };
    let Ok(permit) = state.pending.clone().try_acquire_owned() else {
        return unavailable();
    };
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        work(&state, operation, sub, now)
    })
    .await
    .ok()
    .and_then(Result::ok)
    .unwrap_or_else(unavailable)
}
async fn options() -> Response {
    let mut res = StatusCode::NO_CONTENT.into_response();
    res.headers_mut().insert(
        "allow",
        HeaderValue::from_static("DELETE, GET, HEAD, OPTIONS, POST"),
    );
    res
}
pub(crate) fn router(cfg: config::Config) -> Router {
    let state = Arc::new(Reports {
        path: path(&["REPORTS_SQLITE_PATH"], "/data/community-reports.db"),
        profiles: path(&["SQLITE_PATH"], "/data/players.db"),
        progression: path(
            &["PROGRESSION_SQLITE_PATH", "PROGRESSION_DB_PATH"],
            "/data/progression.db",
        ),
        key: signing_key(env::var("NODE_ENV").as_deref() == Ok("production")),
        config: cfg,
        trusted: config::trusted_ip_header(env::var("TRUSTED_IP_HEADER").ok().as_deref()),
        read_rate: Mutex::default(),
        write_rate: Mutex::default(),
        pending: Arc::new(Semaphore::new(8)),
    });
    Router::new()
        .route(
            "/api/community-reports",
            get(route)
                .post(route)
                .delete(route)
                .options(options)
                .fallback(http::method_not_allowed),
        )
        .route("/api/community-reports/", any(http::trailing))
        .with_state(state)
        .merge(crate::helper_reviews::router())
}
