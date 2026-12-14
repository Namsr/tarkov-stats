use crate::{
    config, http, now_ms, seasonal_capture, seasonal_lifecycle, seasonal_manual_capture,
    seasonal_operator,
    seasonal_refresh_state::{self as queue, Key},
    tracked_profile_sync::{self, Profile},
    tracked_pve_http::{Auth, Source, configured_path},
};
use axum::{
    Json, Router,
    body::to_bytes,
    extract::{Request, State},
    http::{HeaderValue, StatusCode},
    response::{IntoResponse, Response},
    routing::{any, post},
};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde_json::{Value, json};
use std::{env, error::Error, path::PathBuf, sync::Arc, time::Duration};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

type Result<T> = std::result::Result<T, Box<dyn Error>>;
const PATH: &str = "/api/operator/seasonal/refresh";
struct Operator {
    auth: Auth,
    history: PathBuf,
    players: PathBuf,
    source: Option<Source>,
    gate: Arc<Semaphore>,
}
struct Lease {
    cycle: String,
    owner: String,
    key: Key,
}
impl Lease {
    fn active(&self, db: &Connection, at: i64) -> rusqlite::Result<bool> {
        queue::active(db, &self.cycle, &self.owner, &self.key, at)
    }
    fn settle(&self, db: &Connection, outcome: &str, at: i64) -> Result<Option<Value>> {
        queue::settle_locked(db, &self.cycle, &self.owner, &self.key, outcome, at)
    }
}
#[derive(Debug)]
struct LeaseLost;
impl std::fmt::Display for LeaseLost {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Active Seasonal refresh lease not found")
    }
}
impl Error for LeaseLost {}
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
fn error(status: StatusCode, message: &str) -> Response {
    reply(status, json!({"error":message}))
}
fn lost() -> Response {
    error(
        StatusCode::CONFLICT,
        "Active Seasonal refresh lease not found",
    )
}
fn failed() -> Response {
    error(
        StatusCode::SERVICE_UNAVAILABLE,
        "Seasonal progression refresh failed",
    )
}
#[derive(Clone, Copy)]
enum Rejected {
    Missing,
    Fetch,
    Malformed,
    WrongAccount,
    Storage,
}
impl Rejected {
    fn response(self) -> Response {
        match self {
            Self::Missing => error(StatusCode::NOT_FOUND, "Seasonal profile not found"),
            Self::Fetch => error(StatusCode::BAD_GATEWAY, "Failed to fetch Seasonal profile"),
            Self::Malformed => error(StatusCode::BAD_GATEWAY, "Invalid Seasonal profile payload"),
            Self::WrongAccount => {
                error(StatusCode::BAD_GATEWAY, "Seasonal profile account mismatch")
            }
            Self::Storage => error(
                StatusCode::SERVICE_UNAVAILABLE,
                "Seasonal profile storage unavailable",
            ),
        }
    }
}
fn stored(db: &Connection, lease: &Lease) -> rusqlite::Result<Option<i64>> {
    db.query_row("SELECT profile_updated_at FROM player_profiles WHERE mode='seasonal' AND cycle_id=?1 AND aid=?2
      AND confirmed_banned=0 AND NOT EXISTS(SELECT 1 FROM excluded_players WHERE aid=?2)
      UNION ALL SELECT MAX(profile_updated_at) FROM progression_snapshots r WHERE r.mode='seasonal'
       AND r.cycle_id=?1 AND r.aid=?2 AND NOT EXISTS(SELECT 1 FROM player_profiles p
       WHERE p.mode='seasonal' AND p.cycle_id=?1 AND p.aid=?2)
       AND NOT EXISTS(SELECT 1 FROM excluded_players WHERE aid=?2) LIMIT 1",
       params![lease.cycle,lease.key.aid],|r|r.get::<_,Option<i64>>(0)).optional().map(Option::flatten)
}
fn use_last(state: &Operator, lease: &Lease, failure: Rejected) -> Result<Option<Value>> {
    let mut db = queue::open(&state.history, true)?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let at = now_ms();
    if !lease.active(&tx, at)? {
        return Err(LeaseLost.into());
    }
    let result = if let Some(version) = stored(&tx, lease)? {
        lease.settle(&tx, "completed", at)?.ok_or(LeaseLost)?;
        Some(
            json!({"state":"stored","profileUpdatedAt":version,"capture":{"inserted":false,"status":"stored"}}),
        )
    } else if matches!(failure, Rejected::Missing) {
        lease.settle(&tx, "not_found", at)?.ok_or(LeaseLost)?;
        Some(json!({"state":"not_found","capture":{"inserted":false,"status":"not_found"}}))
    } else {
        None
    };
    tx.commit()?;
    Ok(result)
}
enum Capture {
    Stored(Value),
    Failed(Rejected),
    Lost,
}
fn process(
    state: &Operator,
    lease: &Lease,
    payload: std::result::Result<Value, Rejected>,
    options: crate::seasonal_wire::Options,
) -> Result<Capture> {
    let rejected = match payload {
        Ok(document) => {
            let hours = seasonal_lifecycle::trusted(&state.players, lease.key.aid)
                .ok()
                .flatten();
            let checked = |db: &Connection| -> Result<()> {
                if !lease.active(db, now_ms())? {
                    return Err(LeaseLost.into());
                }
                Ok(())
            };
            let finish = |db: &Connection| -> Result<()> {
                lease.settle(db, "completed", now_ms())?.ok_or(LeaseLost)?;
                Ok(())
            };
            let at = now_ms();
            match seasonal_capture::store(
                &state.history,
                &document,
                &options,
                lease.key.aid,
                1,
                at,
                Some(seasonal_capture::Lifecycle {
                    hours,
                    fence: Some(&checked),
                    finish: Some(&finish),
                }),
            ) {
                Ok(v) if v["ok"] == true => {
                    if v["capture"]["inserted"] == true {
                        tracked_profile_sync::mark_average_dirty(
                            &format!("seasonal:{}", lease.cycle),
                            at,
                        );
                    }
                    if v["capture"]["status"] == "stale" {
                        let db = queue::open(&state.history, false)?;
                        if let Some(version) = stored(&db, lease)? {
                            return Ok(Capture::Stored(
                                json!({"state":"stored","profileUpdatedAt":version,
                                    "capture":{"inserted":false,"status":"stored"}}),
                            ));
                        }
                    }
                    return Ok(Capture::Stored(
                        json!({"state":v["state"],"profileUpdatedAt":v["profileUpdatedAt"],"capture":v["capture"]}),
                    ));
                }
                Ok(v) if v["code"] == "account_mismatch" => Rejected::WrongAccount,
                Ok(v)
                    if matches!(
                        v["code"].as_str(),
                        Some("cycle_unavailable" | "cycle_changed")
                    ) =>
                {
                    Rejected::Storage
                }
                Ok(_) => Rejected::Malformed,
                Err(e) if e.is::<LeaseLost>() => return Ok(Capture::Lost),
                Err(_) => Rejected::Storage,
            }
        }
        Err(rejected) => rejected,
    };
    match use_last(state, lease, rejected) {
        Ok(Some(v)) => Ok(Capture::Stored(v)),
        Ok(None) => Ok(Capture::Failed(rejected)),
        Err(e) if e.is::<LeaseLost>() => Ok(Capture::Lost),
        Err(e) => Err(e),
    }
}
async fn capture(
    state: Arc<Operator>,
    lease: Lease,
    config: config::Config,
    permit: OwnedSemaphorePermit,
) -> Response {
    let Some(options) = seasonal_manual_capture::options(&lease.cycle, &config) else {
        return failed();
    };
    let lease = Arc::new(lease);
    let owner = lease.clone();
    let db = state.history.clone();
    let valid = tokio::task::spawn_blocking(move || {
        queue::open(&db, false).and_then(|db| owner.active(&db, now_ms()))
    })
    .await;
    match valid {
        Ok(Ok(true)) => {}
        Ok(Ok(false)) => return lost(),
        _ => return failed(),
    }
    let payload = if let Some((source, url)) = state.source.as_ref().zip(
        env::var("SEASONAL_PROFILE_URL_TEMPLATE")
            .ok()
            .and_then(|template| seasonal_operator::endpoint(&template, lease.key.aid)),
    ) {
        let url = source.seasonal_profile_url(url);
        match tracked_profile_sync::fetch(&source.client, &url).await {
            Ok(Profile::Missing) => Err(Rejected::Missing),
            Ok(Profile::Found(raw)) => {
                serde_json::from_str(raw.get()).map_err(|_| Rejected::Malformed)
            }
            Err("public profile returned invalid JSON") => Err(Rejected::Malformed),
            Err(_) => Err(Rejected::Fetch),
        }
    } else {
        Err(Rejected::Storage)
    };
    let work = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        process(&state, &lease, payload, options).ok()
    })
    .await;
    match work {
        Ok(Some(Capture::Stored(v))) => reply(StatusCode::OK, v),
        Ok(Some(Capture::Failed(f))) => f.response(),
        Ok(Some(Capture::Lost)) => lost(),
        _ => failed(),
    }
}
enum Job {
    Restart { given: usize, rows: Vec<(i64, i64)> },
    Claim,
    Release(Key),
    Skip(Key, String),
    Capture(Key),
}
fn request(data: &Value) -> std::result::Result<Job, &'static str> {
    let action = data["action"].as_str().unwrap_or("");
    match action {
        "restart" => {
            let input = &data["candidates"];
            let given = input
                .as_array()
                .ok_or("Seasonal candidate list is required")?
                .len();
            Ok(Job::Restart {
                given,
                rows: queue::normalized(input)?,
            })
        }
        "claim" => Ok(Job::Claim),
        _ => {
            let (Some(run), Some(candidate), Some(aid)) = (
                queue::positive(&data["runId"]),
                queue::positive(&data["candidateId"]),
                queue::positive(&data["aid"]),
            ) else {
                return Err("Invalid Seasonal refresh candidate");
            };
            let key = Key {
                run,
                candidate,
                aid,
            };
            match action {
                "release" => Ok(Job::Release(key)),
                "capture" => Ok(Job::Capture(key)),
                "skip" => {
                    let outcome = data["outcome"].as_str().unwrap_or("skipped");
                    if !matches!(outcome, "skipped" | "not_found") {
                        return Err("Invalid Seasonal refresh outcome");
                    }
                    Ok(Job::Skip(key, outcome.to_owned()))
                }
                _ => Err("Unsupported Seasonal refresh action"),
            }
        }
    }
}
async fn route(State(state): State<Arc<Operator>>, req: Request) -> Response {
    if !state.auth.allowed(&req) {
        return error(StatusCode::UNAUTHORIZED, "Unauthorized");
    }
    let config = config::Config::from_env();
    let Some(cycle) = config
        .cycle
        .as_deref()
        .filter(|c| config.ready(c, now_ms()))
        .map(str::to_owned)
    else {
        return error(StatusCode::NOT_FOUND, "Seasonal refresh unavailable");
    };
    let payload = tokio::time::timeout(
        Duration::from_secs(2),
        to_bytes(req.into_body(), 512 * 1024),
    )
    .await
    .ok()
    .and_then(std::result::Result::ok)
    .and_then(|bytes| {
        serde_json::from_slice::<Value>(bytes.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(&bytes))
            .ok()
    });
    let Some(payload) = payload.filter(|p| p.is_object() || p.is_array()) else {
        return error(StatusCode::BAD_REQUEST, "Invalid JSON");
    };
    let Some(owner) = payload["owner"]
        .as_str()
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
    else {
        return error(StatusCode::BAD_REQUEST, "owner is required");
    };
    if !payload["cycleId"].is_null() && payload["cycleId"] != cycle {
        return error(StatusCode::CONFLICT, "Seasonal cycle changed");
    }
    let job = match request(&payload) {
        Ok(job) => job,
        Err(e) => return error(StatusCode::BAD_REQUEST, e),
    };
    let Ok(permit) = state.gate.clone().try_acquire_owned() else {
        return failed();
    };
    if let Job::Capture(key) = job {
        return capture(state, Lease { cycle, owner, key }, config, permit).await;
    }
    let work = tokio::task::spawn_blocking(move || -> Option<Option<Value>> {
        let _permit = permit;
        let mut db = queue::open(&state.history, true).ok()?;
        let at = now_ms();
        match job {
            Job::Restart { given, rows } => {
                let mut data = queue::restart(&mut db, &cycle, &owner, &rows, at).ok()?;
                data["received"] = json!(given);
                data["cycleId"] = json!(cycle);
                Some(Some(data))
            }
            Job::Claim => {
                let mut data = queue::claim(&mut db, &cycle, &owner, at).ok()?;
                data["cycleId"] = json!(cycle);
                Some(Some(data))
            }
            Job::Release(key) => queue::release(&mut db, &cycle, &owner, &key, at)
                .map(Some)
                .ok(),
            Job::Skip(key, outcome) => {
                queue::settle(&mut db, &cycle, &owner, &key, &outcome, at).ok()
            }
            Job::Capture(_) => None,
        }
    })
    .await;
    match work {
        Ok(Some(Some(v))) => reply(StatusCode::OK, v),
        Ok(Some(None)) => lost(),
        _ => failed(),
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
        .route("/api/operator/seasonal/refresh/", any(http::trailing))
        .with_state(Arc::new(Operator {
            auth: Auth::new(),
            history: configured_path(
                &["PROGRESSION_SQLITE_PATH", "PROGRESSION_DB_PATH"],
                "/data/progression.db",
            ),
            players: configured_path(&["SQLITE_PATH"], "/data/players.db"),
            source: Source::connect(),
            gate: Arc::new(Semaphore::new(4)),
        }))
}
