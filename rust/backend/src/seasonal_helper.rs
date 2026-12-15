mod claim;
mod verify;

use crate::{
    arena::Limiter,
    config::{self, Config},
    helper_reviews::{cookie, mint, secret_key, set_cookie_header, verify},
    http,
};
use axum::{
    Json, Router,
    body::to_bytes,
    extract::{Request, State},
    http::{HeaderMap, HeaderValue, StatusCode},
    response::{IntoResponse, Response},
    routing::{any, get, post},
};
use ring::hmac;
use rusqlite::{Connection, OpenFlags, OptionalExtension, TransactionBehavior, params};
use serde::Serialize;
use serde_json::{Value, json};
use std::{
    env,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::Semaphore;

const POLL_MS: i64 = 3 * 60_000;
const SESSIONS: &str = "CREATE TABLE IF NOT EXISTS helper_sessions (
    helper_id TEXT PRIMARY KEY, created_at INTEGER NOT NULL, last_seen_at INTEGER NOT NULL,
    polling_until INTEGER NOT NULL
)";
struct Helper {
    key: Option<hmac::Key>,
    cycle: String,
    path: PathBuf,
    players: PathBuf,
    trusted: String,
    secure: bool,
    session: Mutex<Limiter>,
    status: Mutex<Limiter>,
    claim: Mutex<Limiter>,
    verify: Mutex<Limiter>,
    verify_source: Option<crate::tracked_pve_http::Source>,
    verify_network: Arc<Semaphore>,
    verify_levels: verify::LevelCache,
    template: Option<String>,
    skip: Mutex<Limiter>,
    operations: Arc<Semaphore>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Task {
    id: i64,
    mode: &'static str,
    cycle_id: String,
    aid: i64,
    kind: String,
    priority: i64,
    state: &'static str,
    previous_profile_updated_at: Option<i64>,
    lease_owner: String,
    leased_until: i64,
    attempts: i64,
    available_at: i64,
}

fn send(status: StatusCode, data: Value) -> Response {
    let mut response = (status, Json(data)).into_response();
    response
        .headers_mut()
        .insert("cache-control", HeaderValue::from_static("no-store"));
    response
}

fn error(status: StatusCode, message: &'static str) -> Response {
    send(status, json!({"error":message}))
}

fn unavailable(status: StatusCode) -> Response {
    error(status, "Helper unavailable")
}

fn allowed(
    trusted: &str,
    limiter: &Mutex<Limiter>,
    headers: &HeaderMap,
    now: i64,
    max: usize,
) -> bool {
    let ip = headers
        .get(trusted)
        .and_then(|v| v.to_str().ok())
        .map(config::trim)
        .filter(|v| !v.is_empty() && v.len() <= 128)
        .unwrap_or("unknown");
    limiter
        .lock()
        .is_ok_and(|mut limiter| limiter.allow_max(ip, now, max))
}

async fn storage<T: Send + 'static>(
    state: &Arc<Helper>,
    io: impl FnOnce() -> rusqlite::Result<T> + Send + 'static,
) -> Option<T> {
    let permit = state.operations.clone().try_acquire_owned().ok()?;
    let task = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        io()
    });
    tokio::time::timeout(Duration::from_secs(3), task)
        .await
        .ok()?
        .ok()?
        .ok()
}

async fn session(State(state): State<Arc<Helper>>, headers: HeaderMap) -> Response {
    let Some(key) = state.key.as_ref() else {
        return unavailable(StatusCode::NOT_FOUND);
    };
    let now = chrono::Utc::now().timestamp_millis();
    if !allowed(&state.trusted, &state.session, &headers, now, 5) {
        return error(StatusCode::TOO_MANY_REQUESTS, "Rate limit exceeded");
    }
    let Some((sub, token)) = mint(key, now / 1000) else {
        return unavailable(StatusCode::SERVICE_UNAVAILABLE);
    };
    let path = state.path.clone();
    let deadline = now + POLL_MS;
    if storage(&state, move || {
        let mut db = Connection::open(path)?;
        db.busy_timeout(Duration::from_millis(250))?;
        let tx = db.transaction()?;
        tx.execute_batch(SESSIONS)?;
        tx.execute(
            "INSERT INTO helper_sessions(helper_id, created_at, last_seen_at, polling_until)
            VALUES (?1, ?2, ?2, ?3) ON CONFLICT(helper_id) DO UPDATE SET
            last_seen_at=excluded.last_seen_at, polling_until=excluded.polling_until",
            params![sub, now, deadline],
        )?;
        tx.commit()
    })
    .await
    .is_none()
    {
        return unavailable(StatusCode::SERVICE_UNAVAILABLE);
    }
    let mut response = send(StatusCode::OK, json!({"pollingUntil":deadline}));
    response
        .headers_mut()
        .insert("set-cookie", set_cookie_header(&token, state.secure));
    response
}

fn task(row: &rusqlite::Row<'_>) -> rusqlite::Result<Task> {
    Ok(Task {
        id: row.get(0)?,
        mode: "seasonal",
        cycle_id: row.get(1)?,
        aid: row.get(2)?,
        kind: row.get(3)?,
        priority: row.get(4)?,
        state: "leased",
        previous_profile_updated_at: row.get(5)?,
        lease_owner: row.get(6)?,
        leased_until: row.get(7)?,
        attempts: row.get(8)?,
        available_at: row.get(9)?,
    })
}

fn open_existing(path: &Path, flags: OpenFlags) -> rusqlite::Result<Option<Connection>> {
    match Connection::open_with_flags(path, flags) {
        Ok(db) => {
            db.busy_timeout(Duration::from_millis(250))?;
            Ok(Some(db))
        }
        Err(rusqlite::Error::SqliteFailure(code, _))
            if code.code == rusqlite::ErrorCode::CannotOpen
                && matches!(path.try_exists(), Ok(false))
                && path.parent().is_some_and(|parent| parent.is_dir()) =>
        {
            Ok(None)
        }
        Err(error) => Err(error),
    }
}
fn has_table(db: &Connection, table: &str) -> rusqlite::Result<bool> {
    db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name=?1)",
        [table],
        |row| row.get(0),
    )
}
fn inspect(state: &Helper, sub: &str, now: i64) -> rusqlite::Result<Option<Value>> {
    let Some(mut db) = open_existing(&state.path, OpenFlags::SQLITE_OPEN_READ_ONLY)? else {
        return Ok(None);
    };
    let tx = db.transaction()?;
    if !has_table(&tx, "helper_sessions")? {
        return Ok(None);
    }
    let deadline: Option<i64> = tx
        .query_row(
            "SELECT polling_until FROM helper_sessions WHERE helper_id=?1",
            [sub],
            |row| row.get(0),
        )
        .optional()?;
    let Some(deadline) = deadline else {
        return Ok(None);
    };
    let tasks = if has_table(&tx, "scan_tasks")? {
        claim::live_leases(&tx, &state.cycle, sub, now)?
    } else {
        Vec::new()
    };
    Ok(Some(
        json!({"polling":deadline > now, "pollingUntil":deadline, "tasks":tasks}),
    ))
}

enum AuthError {
    Disabled,
    Rate,
    Invalid,
}
impl AuthError {
    fn response(self) -> Response {
        match self {
            Self::Disabled => unavailable(StatusCode::NOT_FOUND),
            Self::Rate => error(StatusCode::TOO_MANY_REQUESTS, "Rate limit exceeded"),
            Self::Invalid => error(StatusCode::UNAUTHORIZED, "Invalid helper session"),
        }
    }
}
fn authorize(
    state: &Helper,
    limiter: &Mutex<Limiter>,
    headers: &HeaderMap,
    now: i64,
    max: usize,
) -> Result<String, AuthError> {
    let key = state.key.as_ref().ok_or(AuthError::Disabled)?;
    if !allowed(&state.trusted, limiter, headers, now, max) {
        return Err(AuthError::Rate);
    }
    cookie(headers)
        .and_then(Result::ok)
        .and_then(|raw| verify(key, &raw, now / 1000))
        .ok_or(AuthError::Invalid)
}
async fn status(State(state): State<Arc<Helper>>, headers: HeaderMap) -> Response {
    let now = chrono::Utc::now().timestamp_millis();
    let sub = match authorize(&state, &state.status, &headers, now, 50) {
        Ok(sub) => sub,
        Err(failure) => return failure.response(),
    };
    let operation = state.clone();
    match storage(&state, move || inspect(&operation, &sub, now)).await {
        Some(Some(result)) => send(StatusCode::OK, result),
        Some(None) => error(StatusCode::NOT_FOUND, "Session not found"),
        None => unavailable(StatusCode::SERVICE_UNAVAILABLE),
    }
}

async fn skip(State(state): State<Arc<Helper>>, request: Request) -> Response {
    let now = chrono::Utc::now().timestamp_millis();
    let sub = match authorize(&state, &state.skip, request.headers(), now, 20) {
        Ok(sub) => sub,
        Err(failure) => return failure.response(),
    };
    let Some(id) = parse_task_id(request).await else {
        return error(StatusCode::BAD_REQUEST, "Invalid request");
    };
    let path = state.path.clone();
    let cycle = state.cycle.clone();
    match storage(&state, move || skip_lease(&path, &sub, &cycle, id)).await {
        Some(true) => send(StatusCode::OK, json!({"skipped":true})),
        Some(false) => error(StatusCode::CONFLICT, "Invalid lease"),
        None => unavailable(StatusCode::SERVICE_UNAVAILABLE),
    }
}

async fn parse_task_id(request: Request) -> Option<i64> {
    let content_type = request.headers().get("content-type")?.to_str().ok()?;
    if !content_type
        .to_ascii_lowercase()
        .starts_with("application/json")
    {
        return None;
    }
    let data = tokio::time::timeout(Duration::from_secs(2), to_bytes(request.into_body(), 4096))
        .await
        .ok()?
        .ok()?;
    let body: Value =
        serde_json::from_slice(data.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(&data)).ok()?;
    let fields = body.as_object()?;
    if fields.len() != 1 {
        return None;
    }
    let id = fields.get("taskId")?.as_f64()?;
    (id.fract() == 0.0 && (1.0..=9_007_199_254_740_991.0).contains(&id)).then_some(id as i64)
}

fn skip_lease(path: &Path, sub: &str, cycle: &str, id: i64) -> rusqlite::Result<bool> {
    let Some(mut db) = open_existing(path, OpenFlags::SQLITE_OPEN_READ_WRITE)? else {
        return Ok(false);
    };
    if !has_table(&db, "scan_tasks")? {
        return Ok(false);
    }
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let now = chrono::Utc::now().timestamp_millis();
    let rows = tx.execute(
        "UPDATE scan_tasks SET state='skipped', lease_owner=NULL, leased_until=NULL,
        updated_at=?1 WHERE id=?2 AND mode='seasonal' AND cycle_id=?3 AND state='leased'
        AND lease_owner=?4 AND leased_until>?1 AND kind IN ('profile','linked_pvp')",
        params![now, id, cycle, sub],
    )?;
    tx.commit()?;
    Ok(rows == 1)
}

async fn session_options() -> Response {
    let mut response = StatusCode::NO_CONTENT.into_response();
    response
        .headers_mut()
        .insert("allow", HeaderValue::from_static("OPTIONS, POST"));
    response
}

fn active(config: &Config, now: i64) -> bool {
    env::var("COMMUNITY_HELPER_ENABLED").as_deref() == Ok("true")
        && env::var("SEASONAL_COLLECTION_SOURCE").as_deref() != Ok("json_feed")
        && config
            .available_cycle
            .as_deref()
            .is_some_and(|cycle| config.ready(cycle, now))
}

pub(crate) fn enabled(config: &Config) -> bool {
    active(config, crate::now_ms()) && secret_key().is_some()
}

pub(crate) fn router(config: &Config) -> Router {
    let cycle = config.available_cycle.clone().unwrap_or_default();
    let enabled = active(config, crate::now_ms());
    let state = Arc::new(Helper {
        key: enabled.then(secret_key).flatten(),
        cycle,
        path: ["PROGRESSION_SQLITE_PATH", "PROGRESSION_DB_PATH"]
            .into_iter()
            .find_map(|key| env::var_os(key).filter(|path| !path.is_empty()))
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("/data/progression.db")),
        players: crate::tracked_pve_http::configured_path(&["SQLITE_PATH"], "/data/players.db"),
        trusted: config::trusted_ip_header(env::var("TRUSTED_IP_HEADER").ok().as_deref()),
        secure: env::var("NODE_ENV").as_deref() == Ok("production"),
        session: Mutex::default(),
        status: Mutex::default(),
        claim: Mutex::default(),
        verify: Mutex::default(),
        verify_source: enabled
            .then(crate::tracked_pve_http::Source::connect)
            .flatten(),
        verify_network: Arc::new(Semaphore::new(4)),
        verify_levels: verify::LevelCache::default(),
        template: env::var("SEASONAL_PROFILE_URL_TEMPLATE").ok(),
        skip: Mutex::default(),
        operations: Arc::new(Semaphore::new(8)),
    });
    Router::new()
        .route(
            "/api/seasonal/helper/session",
            post(session)
                .options(session_options)
                .fallback(http::method_not_allowed),
        )
        .route("/api/seasonal/helper/session/", any(http::trailing))
        .route(
            "/api/seasonal/helper/status",
            get(status)
                .options(http::options)
                .fallback(http::method_not_allowed),
        )
        .route("/api/seasonal/helper/status/", any(http::trailing))
        .route(
            "/api/seasonal/helper/claim",
            post(claim::respond)
                .options(session_options)
                .fallback(http::method_not_allowed),
        )
        .route("/api/seasonal/helper/claim/", any(http::trailing))
        .route(
            "/api/seasonal/helper/verify",
            post(verify::respond)
                .options(session_options)
                .fallback(http::method_not_allowed),
        )
        .route("/api/seasonal/helper/verify/", any(http::trailing))
        .route(
            "/api/seasonal/helper/skip",
            post(skip)
                .options(session_options)
                .fallback(http::method_not_allowed),
        )
        .route("/api/seasonal/helper/skip/", any(http::trailing))
        .with_state(state)
}
