use crate::{
    admin_access::{AdminAuth, respond},
    http,
};
use axum::{
    Router,
    extract::State,
    http::{HeaderMap, HeaderValue, StatusCode},
    response::Response,
    routing::{any, get},
};
use rusqlite::{Connection, OpenFlags, OptionalExtension};
use serde_json::{Value, json};
use std::{
    env,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use tokio::sync::Semaphore;

const LEASE_MS: i64 = 30 * 60_000;
const MAX_SNAPSHOT_BYTES: i64 = 256 * 1024;
struct Audit {
    auth: AdminAuth,
    path: PathBuf,
    pending: Arc<Semaphore>,
}

fn private(data: Value, status: StatusCode) -> Response {
    let mut response = respond(status, data);
    response
        .headers_mut()
        .insert("referrer-policy", HeaderValue::from_static("no-referrer"));
    response
}

fn idle() -> Value {
    json!({"available":true,"running":false,"runId":null,"startedAt":null,"error":null,"snapshot":null})
}

fn view(db: &Connection, now: i64) -> rusqlite::Result<Value> {
    let exists: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='admin_data_audit_state')",
        [], |row| row.get(0),
    )?;
    if !exists {
        return Ok(idle());
    }
    db.query_row(
        "SELECT status, run_id, started_at, error,
        CASE WHEN length(CAST(result_json AS BLOB))<=?1 THEN result_json ELSE NULL END
        FROM admin_data_audit_state WHERE id=1",
        [MAX_SNAPSHOT_BYTES],
        |row| {
            let status: String = row.get(0)?;
            let id: String = row.get(1)?;
            let started: i64 = row.get(2)?;
            let error: Option<String> = row.get(3)?;
            let raw: Option<String> = row.get(4)?;
            let started = (started > 0).then_some(started);
            let running =
                status == "running" && started.is_some_and(|at| at > now.saturating_sub(LEASE_MS));
            let snapshot = raw
                .as_deref()
                .and_then(|raw| serde_json::from_str::<Value>(raw).ok())
                .filter(|value| {
                    value["version"].as_f64() == Some(2.) && value["datasets"].is_array()
                });
            Ok(
                json!({"available":true,"running":running,"runId":running.then_some(id),
            "startedAt":started,"error":error,"snapshot":snapshot}),
            )
        },
    )
    .optional()
    .map(|row| row.unwrap_or_else(idle))
}

fn read(path: &Path, now: i64) -> rusqlite::Result<Value> {
    let db = match Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY) {
        Ok(db) => db,
        Err(rusqlite::Error::SqliteFailure(code, _))
            if code.code == rusqlite::ErrorCode::CannotOpen
                && matches!(path.try_exists(), Ok(false))
                && path.parent().is_some_and(|parent| parent.is_dir()) =>
        {
            return Ok(idle());
        }
        Err(error) => return Err(error),
    };
    db.busy_timeout(Duration::from_millis(250))?;
    view(&db, now)
}

async fn get_state(State(state): State<Arc<Audit>>, headers: HeaderMap) -> Response {
    let now = crate::now_ms();
    if let Err(status) = state.auth.require(&headers, now) {
        return private(json!({"error":"admin_access_denied"}), status);
    }
    let result = if let Ok(permit) = state.pending.clone().try_acquire_owned() {
        let io = tokio::task::spawn_blocking(move || {
            let _permit = permit;
            read(&state.path, now)
        });
        tokio::time::timeout(Duration::from_secs(2), io)
            .await
            .ok()
            .and_then(Result::ok)
            .and_then(Result::ok)
    } else {
        None
    };
    private(
        result.unwrap_or_else(|| {
            json!({
                "available":false,"running":false,"snapshot":null,"error":"storage_unavailable"
            })
        }),
        StatusCode::OK,
    )
}

pub(crate) fn router() -> Router {
    let path = env::var_os("ADMIN_ANALYTICS_SQLITE_PATH")
        .filter(|path| !path.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/data/admin-analytics.db"));
    Router::new()
        .route(
            "/api/admin/data-audit",
            get(get_state)
                .options(http::options)
                .fallback(http::method_not_allowed),
        )
        .route("/api/admin/data-audit/", any(http::trailing))
        .with_state(Arc::new(Audit {
            auth: AdminAuth::new(),
            path,
            pending: Arc::new(Semaphore::new(4)),
        }))
}
