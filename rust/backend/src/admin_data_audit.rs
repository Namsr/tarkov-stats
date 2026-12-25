use crate::{
    admin_access::{AdminAuth, respond},
    config, http,
    showcase_admin::{allowed_origin, configured_origin},
};
use axum::{
    Router,
    extract::{Request, State},
    http::{HeaderMap, HeaderValue, StatusCode},
    response::Response,
    routing::{any, get},
};
use rusqlite::{Connection, OpenFlags, OptionalExtension, TransactionBehavior, params};
use serde_json::{Value, json};
use std::{
    env,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use tokio::sync::Semaphore;

mod counts;

const LEASE_MS: i64 = 30 * 60_000;
const MAX_SNAPSHOT_BYTES: i64 = 256 * 1024;
struct Audit {
    auth: AdminAuth,
    path: PathBuf,
    players: PathBuf,
    progression: PathBuf,
    cycle: Option<String>,
    origin: Option<url::Origin>,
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

const SCHEMA: &str = "CREATE TABLE IF NOT EXISTS admin_data_audit_state (
    id INTEGER PRIMARY KEY CHECK(id=1),
    status TEXT NOT NULL CHECK(status IN ('running','success','partial','error')),
    run_id TEXT NOT NULL, started_at INTEGER NOT NULL, finished_at INTEGER,
    result_json TEXT, error TEXT
)";

enum RunFailure {
    Storage,
    Interrupted,
}
fn run_id() -> Option<String> {
    use ring::rand::{SecureRandom, SystemRandom};
    use std::fmt::Write as _;
    let mut bytes = [0u8; 16];
    SystemRandom::new().fill(&mut bytes).ok()?;
    bytes[6] = 0x40 | (bytes[6] & 15);
    bytes[8] = 0x80 | (bytes[8] & 63);
    let mut id = String::with_capacity(36);
    for (i, value) in bytes.into_iter().enumerate() {
        if matches!(i, 4 | 6 | 8 | 10) {
            id.push('-');
        }
        write!(&mut id, "{value:02x}").ok()?;
    }
    Some(id)
}

fn execute(state: &Audit, id: &str) -> Result<(StatusCode, Value), RunFailure> {
    let mut db = Connection::open(&state.path).map_err(|_| RunFailure::Storage)?;
    db.busy_timeout(Duration::from_millis(250))
        .map_err(|_| RunFailure::Storage)?;
    let claim = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|_| RunFailure::Storage)?;
    claim
        .execute_batch(SCHEMA)
        .map_err(|_| RunFailure::Storage)?;
    let start = crate::now_ms();
    let before = view(&claim, start).map_err(|_| RunFailure::Storage)?;
    if before["running"] == true {
        return Ok((StatusCode::CONFLICT, before));
    }
    claim.execute("INSERT INTO admin_data_audit_state
        (id,status,run_id,started_at,finished_at,result_json,error) VALUES(1,'running',?1,?2,NULL,NULL,NULL)
        ON CONFLICT(id) DO UPDATE SET status='running',run_id=excluded.run_id,
        started_at=excluded.started_at,finished_at=NULL,error=NULL",
        params![id,start]).map_err(|_| RunFailure::Storage)?;
    claim.commit().map_err(|_| RunFailure::Storage)?;

    let local = counts::collect(&state.players, &state.progression, state.cycle.as_deref());
    let finished = crate::now_ms();
    let available = local.iter().filter(|row| row.available()).count();
    let status = if available == local.len() {
        "success"
    } else if available > 0 {
        "partial"
    } else {
        "error"
    };
    let issue = (status == "error").then_some("sync_metadata_unavailable");
    let report = json!({"version":2,"runId":id,"status":status,"startedAt":start,"finishedAt":finished,"datasets":local});
    let finalize = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|_| RunFailure::Interrupted)?;
    let affected = finalize
        .execute(
            "UPDATE admin_data_audit_state
        SET status=?1,finished_at=?2,result_json=?3,error=?4 WHERE id=1 AND run_id=?5
        AND status='running'",
            params![status, finished, report.to_string(), issue, id],
        )
        .map_err(|_| RunFailure::Interrupted)?;
    if affected != 1 {
        return Err(RunFailure::Interrupted);
    }
    let view = view(&finalize, finished).map_err(|_| RunFailure::Interrupted)?;
    finalize.commit().map_err(|_| RunFailure::Interrupted)?;
    Ok((StatusCode::OK, view))
}

fn storage_unavailable() -> Response {
    private(
        json!({"error":"storage_unavailable","available":false,"running":false,"snapshot":null}),
        StatusCode::SERVICE_UNAVAILABLE,
    )
}
fn run_failed() -> Response {
    private(
        json!({"error":"audit_failed","available":true,"running":false,"snapshot":null}),
        StatusCode::SERVICE_UNAVAILABLE,
    )
}
async fn await_run(
    job: tokio::task::JoinHandle<Result<(StatusCode, Value), RunFailure>>,
    timeout: Duration,
) -> Response {
    match tokio::time::timeout(timeout, job).await {
        Ok(Ok(Ok((status, report)))) => private(report, status),
        Ok(Ok(Err(RunFailure::Storage))) => storage_unavailable(),
        Ok(_) => run_failed(),
        // Dropping the join handle does not stop spawn_blocking. A later GET
        // is authoritative; do not report the still-pending run as finished.
        Err(_) => private(
            json!({"error":"audit_timeout","available":null,"running":null,"snapshot":null}),
            StatusCode::SERVICE_UNAVAILABLE,
        ),
    }
}

async fn run(State(state): State<Arc<Audit>>, request: Request) -> Response {
    let headers = request.headers();
    if let Err(status) = state.auth.require(headers, crate::now_ms()) {
        let reason = if status == StatusCode::UNAUTHORIZED {
            "Unauthorized"
        } else {
            "Forbidden"
        };
        return private(json!({"error":reason}), status);
    }
    let content_type = headers
        .get("content-type")
        .and_then(|raw| raw.to_str().ok())
        .and_then(|raw| raw.split(';').next())
        .map(config::trim);
    if !content_type.is_some_and(|value| value.eq_ignore_ascii_case("application/json")) {
        return private(
            json!({"error":"Content-Type must be application/json"}),
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
        );
    }
    if !allowed_origin(headers, state.origin.as_ref()) {
        return private(json!({"error":"Invalid origin"}), StatusCode::FORBIDDEN);
    }
    // There are no client inputs to this operation. Neither path, cycle, nor counts
    // can be overridden by the request body.
    let Ok(permit) = state.pending.clone().try_acquire_owned() else {
        return storage_unavailable();
    };
    let Some(id) = run_id() else {
        return run_failed();
    };
    let job = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        execute(&state, &id)
    });
    await_run(job, Duration::from_secs(10)).await
}
async fn options() -> Response {
    let mut response = http::options().await;
    response.headers_mut().insert(
        "allow",
        HeaderValue::from_static("GET, HEAD, OPTIONS, POST"),
    );
    response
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
                .post(run)
                .options(options)
                .fallback(http::method_not_allowed),
        )
        .route("/api/admin/data-audit/", any(http::trailing))
        .with_state(Arc::new(Audit {
            auth: AdminAuth::new(),
            players: path_from(&["SQLITE_PATH"], "/data/players.db"),
            progression: path_from(
                &["PROGRESSION_SQLITE_PATH", "PROGRESSION_DB_PATH"],
                "/data/progression.db",
            ),
            cycle: env::var("SEASONAL_CYCLE_ID")
                .ok()
                .map(|id| config::trim(&id).to_owned())
                .filter(|id| !id.is_empty()),
            origin: configured_origin(),
            path,
            pending: Arc::new(Semaphore::new(4)),
        }))
}

fn path_from(keys: &[&str], default: &str) -> PathBuf {
    keys.iter()
        .find_map(|key| env::var_os(key).filter(|value| !value.is_empty()))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(default))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn waiter_timeout_does_not_claim_blocking_audit_has_finished() {
        let (started_tx, started_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let (done_tx, done_rx) = tokio::sync::oneshot::channel();
        let job = tokio::task::spawn_blocking(move || {
            started_tx.send(()).unwrap();
            release_rx.recv_timeout(Duration::from_secs(5)).unwrap();
            done_tx.send(()).unwrap();
            Ok((StatusCode::OK, idle()))
        });
        started_rx.await.unwrap();
        let response = await_run(job, Duration::from_millis(1)).await;
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        let wire = axum::body::to_bytes(response.into_body(), 4096)
            .await
            .unwrap();
        let body: Value = serde_json::from_slice(&wire).unwrap();
        assert_eq!(body["error"], "audit_timeout");
        assert_eq!(body["running"], Value::Null);
        release_tx.send(()).unwrap();
        done_rx.await.unwrap();
    }
}
