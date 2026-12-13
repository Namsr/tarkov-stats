use crate::{
    arena::Limiter,
    config::{self, Config},
    helper_reviews::{cookie, mint, secret_key, set_cookie_header, verify},
    http,
};
use axum::{
    Json, Router,
    extract::State,
    http::{HeaderMap, HeaderValue, StatusCode},
    response::{IntoResponse, Response},
    routing::{any, get, post},
};
use ring::hmac;
use rusqlite::{Connection, OpenFlags, OptionalExtension, params};
use serde::Serialize;
use serde_json::{Value, json};
use std::{
    env,
    path::PathBuf,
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
    trusted: String,
    secure: bool,
    session: Mutex<Limiter>,
    status: Mutex<Limiter>,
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

fn inspect(state: &Helper, sub: &str, now: i64) -> rusqlite::Result<Option<Value>> {
    let mut db = match Connection::open_with_flags(&state.path, OpenFlags::SQLITE_OPEN_READ_ONLY) {
        Ok(db) => db,
        Err(rusqlite::Error::SqliteFailure(code, _))
            if code.code == rusqlite::ErrorCode::CannotOpen
                && matches!(state.path.try_exists(), Ok(false))
                && state.path.parent().is_some_and(|parent| parent.is_dir()) =>
        {
            return Ok(None);
        }
        Err(error) => return Err(error),
    };
    db.busy_timeout(Duration::from_millis(250))?;
    let tx = db.transaction()?;
    let sessions: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='helper_sessions')",
        [],
        |row| row.get(0),
    )?;
    if !sessions {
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
    let has_tasks: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='scan_tasks')",
        [],
        |row| row.get(0),
    )?;
    let tasks = if has_tasks {
        let mut stmt = tx.prepare(
            "SELECT id, cycle_id, aid, kind, priority, previous_profile_updated_at,
            lease_owner, leased_until, attempts, available_at FROM scan_tasks WHERE mode='seasonal'
            AND cycle_id=?1 AND lease_owner=?2 AND state='leased' AND leased_until>?3 ORDER BY id",
        )?;
        stmt.query_map(params![state.cycle, sub, now], |row| {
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
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?
    } else {
        Vec::new()
    };
    Ok(Some(
        json!({"polling":deadline > now, "pollingUntil":deadline, "tasks":tasks}),
    ))
}

async fn status(State(state): State<Arc<Helper>>, headers: HeaderMap) -> Response {
    let Some(key) = state.key.as_ref() else {
        return unavailable(StatusCode::NOT_FOUND);
    };
    let now = chrono::Utc::now().timestamp_millis();
    if !allowed(&state.trusted, &state.status, &headers, now, 50) {
        return error(StatusCode::TOO_MANY_REQUESTS, "Rate limit exceeded");
    }
    let Some(sub) = cookie(&headers)
        .and_then(Result::ok)
        .and_then(|raw| verify(key, &raw, now / 1000))
    else {
        return error(StatusCode::UNAUTHORIZED, "Invalid helper session");
    };
    let operation = state.clone();
    match storage(&state, move || inspect(&operation, &sub, now)).await {
        Some(Some(result)) => send(StatusCode::OK, result),
        Some(None) => error(StatusCode::NOT_FOUND, "Session not found"),
        None => unavailable(StatusCode::SERVICE_UNAVAILABLE),
    }
}

async fn session_options() -> Response {
    let mut response = StatusCode::NO_CONTENT.into_response();
    response
        .headers_mut()
        .insert("allow", HeaderValue::from_static("OPTIONS, POST"));
    response
}

pub(crate) fn router(config: &Config) -> Router {
    let cycle = config.available_cycle.clone().unwrap_or_default();
    let now = chrono::Utc::now().timestamp_millis();
    let enabled = env::var("COMMUNITY_HELPER_ENABLED").as_deref() == Ok("true")
        && env::var("SEASONAL_COLLECTION_SOURCE").as_deref() != Ok("json_feed")
        && config.ready(&cycle, now);
    let state = Arc::new(Helper {
        key: if enabled { secret_key() } else { None },
        cycle,
        path: ["PROGRESSION_SQLITE_PATH", "PROGRESSION_DB_PATH"]
            .into_iter()
            .find_map(|key| env::var_os(key).filter(|path| !path.is_empty()))
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("/data/progression.db")),
        trusted: config::trusted_ip_header(env::var("TRUSTED_IP_HEADER").ok().as_deref()),
        secure: env::var("NODE_ENV").as_deref() == Ok("production"),
        session: Mutex::default(),
        status: Mutex::default(),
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
        .with_state(state)
}
