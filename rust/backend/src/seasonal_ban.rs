use crate::{
    config, http, now_ms,
    tracked_pve_http::{Auth, configured_path},
};
use axum::{
    Json, Router,
    body::to_bytes,
    extract::{Request, State},
    http::{HeaderValue, StatusCode},
    response::{IntoResponse, Response},
    routing::{any, post},
};
use rusqlite::{Connection, OpenFlags, TransactionBehavior, params};
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use tokio::sync::Semaphore;

const PATH: &str = "/api/operator/seasonal/ban";
struct Operator {
    auth: Auth,
    path: PathBuf,
    requests: Arc<Semaphore>,
}
struct Evidence {
    run: i64,
    task: i64,
    aid: i64,
    cycle: String,
    owner: String,
}

fn parse(value: &Value) -> Option<Evidence> {
    let safe = |key: &str| {
        value
            .get(key)?
            .as_f64()
            .filter(|n| n.fract() == 0.0 && (1.0..=9_007_199_254_740_991.0).contains(n))
            .map(|n| n as i64)
    };
    if value["evidence"] != "tarkov_dev_name_search_absence" {
        return None;
    }
    let cycle = value["cycleId"].as_str()?.to_owned();
    let owner = value["owner"].as_str()?.to_owned();
    if config::trim(&cycle).is_empty() || config::trim(&owner).is_empty() {
        return None;
    }
    Some(Evidence {
        run: safe("runId")?,
        task: safe("taskId")?,
        aid: safe("aid")?,
        cycle,
        owner,
    })
}
fn write(path: &Path, job: &Evidence, at: i64) -> rusqlite::Result<bool> {
    let mut db = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    db.busy_timeout(Duration::from_millis(250))?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let lease: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM scan_runs r JOIN scan_tasks t
        ON r.mode=t.mode AND r.cycle_id=t.cycle_id WHERE r.mode='seasonal' AND r.cycle_id=?1
        AND r.id=?2 AND r.state='running' AND r.owner=?3
        AND t.id=?4 AND t.aid=?5 AND t.kind='ban_check' AND t.state='leased'
        AND t.lease_owner=?3 AND t.leased_until>?6)",
        params![job.cycle, job.run, job.owner, job.task, job.aid, at],
        |r| r.get(0),
    )?;
    if !lease {
        return Ok(false);
    }
    if tx.execute(
        "UPDATE player_profiles SET confirmed_banned=1
        WHERE mode='seasonal' AND cycle_id=?1 AND aid=?2",
        params![job.cycle, job.aid],
    )? != 1
    {
        return Ok(false);
    }
    tx.execute(
        "INSERT INTO upstream_ban_confirmations(aid,mode,cycle_id,source,confirmed_at)
      VALUES(?1,'seasonal',?2,'seasonal_upstream',?3)
      ON CONFLICT(aid,mode,cycle_id,source) DO UPDATE SET
      confirmed_at=MAX(upstream_ban_confirmations.confirmed_at,excluded.confirmed_at)",
        params![job.aid, job.cycle, at],
    )?;
    tx.execute(
        "UPDATE scan_members SET active=0 WHERE mode='seasonal' AND cycle_id=?1 AND aid=?2",
        params![job.cycle, job.aid],
    )?;
    tx.commit()?;
    Ok(true)
}
fn reply(status: StatusCode, data: Value) -> Response {
    let mut result = (status, Json(data)).into_response();
    result
        .headers_mut()
        .insert("cache-control", HeaderValue::from_static("no-store"));
    result
        .headers_mut()
        .insert("referrer-policy", HeaderValue::from_static("no-referrer"));
    result
}
fn error(status: StatusCode, text: &str) -> Response {
    reply(status, json!({"error":text}))
}
async fn route(State(state): State<Arc<Operator>>, request: Request) -> Response {
    if !state.auth.allowed(&request) {
        return error(StatusCode::UNAUTHORIZED, "Unauthorized");
    }
    let config = config::Config::from_env();
    if config
        .cycle
        .as_deref()
        .is_none_or(|cycle| !config.ready(cycle, now_ms()))
    {
        return error(StatusCode::NOT_FOUND, "Seasonal scanner unavailable");
    }
    let body = tokio::time::timeout(Duration::from_secs(2), to_bytes(request.into_body(), 8192))
        .await
        .ok()
        .and_then(Result::ok)
        .and_then(|bytes| {
            serde_json::from_slice::<Value>(
                bytes.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(&bytes),
            )
            .ok()
        });
    let Some(job) = body.as_ref().and_then(parse) else {
        return error(StatusCode::BAD_REQUEST, "Invalid ban confirmation");
    };
    let Ok(permit) = state.requests.clone().try_acquire_owned() else {
        return error(StatusCode::SERVICE_UNAVAILABLE, "Ban confirmation failed");
    };
    match tokio::task::spawn_blocking(move || {
        let _permit = permit;
        write(&state.path, &job, now_ms())
    })
    .await
    {
        Ok(Ok(true)) => reply(StatusCode::OK, json!({"ok":true})),
        Ok(Ok(false)) => error(StatusCode::CONFLICT, "Ban confirmation failed"),
        _ => error(StatusCode::SERVICE_UNAVAILABLE, "Ban confirmation failed"),
    }
}
async fn options() -> Response {
    let mut result = StatusCode::NO_CONTENT.into_response();
    result
        .headers_mut()
        .insert("allow", HeaderValue::from_static("OPTIONS, POST"));
    result
}
pub(crate) fn router() -> Router {
    Router::new()
        .route(
            PATH,
            post(route)
                .options(options)
                .fallback(http::method_not_allowed),
        )
        .route("/api/operator/seasonal/ban/", any(http::trailing))
        .with_state(Arc::new(Operator {
            auth: Auth::new(),
            path: configured_path(
                &["PROGRESSION_SQLITE_PATH", "PROGRESSION_DB_PATH"],
                "/data/progression.db",
            ),
            requests: Arc::new(Semaphore::new(4)),
        }))
}
