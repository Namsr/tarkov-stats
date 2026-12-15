use crate::{
    config, http, now_ms, seasonal_scanner_prep,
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
use rusqlite::{Connection, OpenFlags, OptionalExtension, TransactionBehavior, params};
use serde_json::{Value, json};
use std::{env, error::Error, path::PathBuf, sync::Arc, time::Duration};
use tokio::sync::Semaphore;

const PATH: &str = "/api/operator/seasonal/run";
type Result<T> = std::result::Result<T, Box<dyn Error>>;
struct App {
    auth: Auth,
    history: PathBuf,
    players: PathBuf,
    concurrent: Arc<Semaphore>,
}
enum Work {
    Claim {
        owner: String,
    },
    Outcome {
        run: i64,
        task: i64,
        owner: String,
        outcome: String,
        detail: Option<String>,
    },
}
enum Answer {
    Success(Value),
    Conflict,
    LongDetail,
}
fn result_json(status: StatusCode, value: Value) -> Response {
    let mut res = (status, Json(value)).into_response();
    res.headers_mut()
        .insert("cache-control", HeaderValue::from_static("no-store"));
    res.headers_mut()
        .insert("referrer-policy", HeaderValue::from_static("no-referrer"));
    res
}
fn error(status: StatusCode, e: &str) -> Response {
    result_json(status, json!({"error":e}))
}
fn parse(cycle: &str, value: Value) -> std::result::Result<Work, (StatusCode, &'static str)> {
    let field = |key: &str| value[key].as_str().map(str::to_owned);
    let id = |key: &str| {
        value[key]
            .as_f64()
            .filter(|n| n.fract() == 0.0 && (1.0..=9_007_199_254_740_991.0).contains(n))
            .map(|n| n as i64)
    };
    match value["action"].as_str() {
        Some("claim") => {
            let (Some(id), Some(owner)) = (field("cycleId"), field("owner")) else {
                return Err((StatusCode::BAD_REQUEST, "cycleId and owner are required"));
            };
            if id != cycle {
                return Err((StatusCode::CONFLICT, "Seasonal scanner unavailable"));
            }
            if owner.len() > 128
                || owner.is_empty()
                || !owner
                    .bytes()
                    .enumerate()
                    .all(|(i, b)| b.is_ascii_alphanumeric() || i > 0 && b"._-".contains(&b))
            {
                return Err((
                    StatusCode::SERVICE_UNAVAILABLE,
                    "Operator queue unavailable",
                ));
            }
            Ok(Work::Claim { owner })
        }
        Some("outcome") => {
            let (Some(run), Some(task), Some(owner), Some(outcome)) =
                (id("runId"), id("taskId"), field("owner"), field("outcome"))
            else {
                return Err((StatusCode::BAD_REQUEST, "Invalid outcome"));
            };
            let detail = field("detail");
            if (!value["detail"].is_null() && detail.is_none())
                || !matches!(
                    outcome.as_str(),
                    "completed"
                        | "skipped"
                        | "not_found"
                        | "rate_limited"
                        | "upstream_error"
                        | "schema_error"
                )
            {
                return Err((StatusCode::BAD_REQUEST, "Invalid outcome"));
            }
            Ok(Work::Outcome {
                run,
                task,
                owner,
                outcome,
                detail,
            })
        }
        _ => Err((StatusCode::BAD_REQUEST, "Unsupported action")),
    }
}
fn run_row(db: &Connection, id: i64) -> Result<Value> {
    let raw:String=db.query_row("SELECT json_object('id',id,'mode',mode,'cycleId',cycle_id,'owner',owner,
        'state',state,'consecutiveErrors',consecutive_errors,'startedAt',started_at,'updatedAt',updated_at,
        'finishedAt',finished_at) FROM scan_runs WHERE id=?1",[id],|r|r.get(0))?;
    Ok(serde_json::from_str(&raw)?)
}
fn task_row(db: &Connection, id: i64) -> Result<Value> {
    let raw: String = db.query_row(
        "SELECT json_object('id',id,'mode',mode,'cycleId',cycle_id,'aid',aid,'kind',kind,
       'priority',priority,'state',state,'previousProfileUpdatedAt',previous_profile_updated_at,
       'leaseOwner',lease_owner,'leasedUntil',leased_until,'attempts',attempts,
       'availableAt',available_at)
       FROM scan_tasks WHERE id=?1",
        [id],
        |r| r.get(0),
    )?;
    Ok(serde_json::from_str(&raw)?)
}
fn claim(db: &mut Connection, cycle: &str, owner: &str, at: i64) -> Result<Value> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let id = tx
        .query_row(
            "SELECT id FROM scan_runs WHERE mode='seasonal' AND cycle_id=?1 AND owner=?2
        AND state='running' ORDER BY id DESC LIMIT 1",
            params![cycle, owner],
            |r| r.get::<_, i64>(0),
        )
        .optional()?;
    let run = if let Some(id) = id {
        id
    } else {
        tx.execute(
            "INSERT INTO scan_runs(mode,cycle_id,owner,state,started_at,updated_at)
            VALUES('seasonal',?1,?2,'running',?3,?3)",
            params![cycle, owner, at],
        )?;
        tx.last_insert_rowid()
    };
    let task=tx.query_row("SELECT id FROM scan_tasks WHERE mode='seasonal' AND cycle_id=?1 AND available_at<=?2
       AND kind IN ('profile','linked_pvp','ban_check') AND (state='queued' OR (state='leased' AND leased_until<=?2))
       ORDER BY priority,available_at,created_at,id LIMIT 1",params![cycle,at],|r|r.get::<_,i64>(0)).optional()?;
    let result = if let Some(task) = task {
        tx.execute(
            "UPDATE scan_tasks SET state='leased',lease_owner=?1,leased_until=?2,
           attempts=attempts+1,updated_at=?3 WHERE id=?4",
            params![owner, at + 5 * 60_000, at, task],
        )?;
        tx.execute(
            "UPDATE scan_runs SET updated_at=?1 WHERE id=?2",
            params![at, run],
        )?;
        json!({"run":run_row(&tx,run)?,"task":task_row(&tx,task)?})
    } else {
        let retry = tx.query_row(
            "SELECT MIN(leased_until) FROM scan_tasks WHERE mode='seasonal' AND cycle_id=?1
          AND state='leased' AND lease_owner=?2 AND leased_until>?3",
            params![cycle, owner, at],
            |r| r.get::<_, Option<i64>>(0),
        )?;
        if let Some(retry) = retry {
            json!({"run":run_row(&tx,run)?,"task":null,"retryAt":retry})
        } else {
            tx.execute(
                "UPDATE scan_runs SET state='completed',updated_at=?1,finished_at=?1 WHERE id=?2",
                params![at, run],
            )?;
            json!({"run":run_row(&tx,run)?,"task":null})
        }
    };
    tx.commit()?;
    Ok(result)
}
fn followup(db: &mut Connection, cycle: &str, task: i64, at: i64) -> rusqlite::Result<()> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    followup_locked(&tx, cycle, task, at)?;
    tx.commit()
}

pub(crate) fn followup_locked(
    db: &Connection,
    cycle: &str,
    task: i64,
    at: i64,
) -> rusqlite::Result<()> {
    let selected = db
        .query_row(
            "SELECT aid,kind,previous_profile_updated_at FROM scan_tasks
         WHERE id=?1 AND mode='seasonal' AND cycle_id=?2 AND state='completed'",
            params![task, cycle],
            |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, Option<i64>>(2)?,
                ))
            },
        )
        .optional()?;
    if let Some((aid, kind, prev)) = selected.filter(|(_, kind, _)| kind != "ban_check") {
        let saved = db
            .query_row(
                "SELECT profile_updated_at,snapshot_count,confirmed_banned FROM player_profiles
           WHERE mode='seasonal' AND cycle_id=?1 AND aid=?2",
                params![cycle, aid],
                |r| {
                    Ok((
                        r.get::<_, i64>(0)?,
                        r.get::<_, i64>(1)?,
                        r.get::<_, bool>(2)?,
                    ))
                },
            )
            .optional()?;
        if !saved.is_some_and(|(_, _, banned)| banned) {
            match kind.as_str() {
                "linked_pvp" => seasonal_scanner_prep::enqueue(
                    db,
                    cycle,
                    aid,
                    "profile",
                    if saved.is_some_and(|(_, n, _)| n > 0) {
                        3
                    } else {
                        4
                    },
                    saved.map(|(version, _, _)| version),
                    at,
                )?,
                "profile" => {
                    if let Some((version, 1, _)) =
                        saved.filter(|(version, _, _)| prev.is_none_or(|v| *version > v))
                    {
                        seasonal_scanner_prep::enqueue(
                            db,
                            cycle,
                            aid,
                            "profile",
                            3,
                            Some(version),
                            at,
                        )?;
                    }
                }
                _ => {}
            }
        }
    }
    Ok(())
}
struct Outcome<'a> {
    run: i64,
    task: i64,
    owner: &'a str,
    kind: &'a str,
    detail: Option<&'a str>,
}
fn report_outcome(db: &mut Connection, cycle: &str, input: Outcome<'_>, at: i64) -> Result<Answer> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let related=tx.query_row("SELECT r.consecutive_errors,t.attempts FROM scan_runs r JOIN scan_tasks t
        ON r.mode=t.mode AND r.cycle_id=t.cycle_id WHERE r.mode='seasonal' AND r.cycle_id=?1 AND
        r.id=?2 AND r.owner=?3 AND r.state='running' AND t.id=?4 AND t.state='leased' AND t.lease_owner=?3 AND t.leased_until>?5",
        params![cycle,input.run,input.owner,input.task,at],|r|Ok((r.get::<_,i64>(0)?,r.get::<_,i64>(1)?))).optional()?;
    let Some((prior, attempts)) = related else {
        return Ok(Answer::Conflict);
    };
    if input
        .detail
        .is_some_and(|detail| detail.encode_utf16().count() > 500)
    {
        return Ok(Answer::LongDetail);
    }
    tx.execute(
        "INSERT INTO scan_task_outcomes(run_id,task_id,attempt,outcome,detail,created_at)
       VALUES(?1,?2,?3,?4,?5,?6)",
        params![
            input.run,
            input.task,
            attempts,
            input.kind,
            input.detail,
            at
        ],
    )?;
    let system = matches!(
        input.kind,
        "rate_limited" | "upstream_error" | "schema_error"
    );
    tx.execute("UPDATE scan_tasks SET state=?1,lease_owner=NULL,leased_until=NULL,consecutive_errors=?2,updated_at=?3 WHERE id=?4",
        params![input.kind,i64::from(system),at,input.task])?;
    let count = if system { prior + 1 } else { 0 };
    let open = count < 5;
    tx.execute("UPDATE scan_runs SET state=?1,consecutive_errors=?2,updated_at=?3,finished_at=?4 WHERE id=?5",
        params![if open{"running"}else{"stopped"},count,at,(!open).then_some(at),input.run])?;
    tx.commit()?;
    if input.kind == "completed" && followup(db, cycle, input.task, at).is_err() {
        eprintln!("Seasonal scanner follow-up failed after recording an outcome");
    }
    Ok(Answer::Success(
        json!({"stopped":!open,"exitCode":i64::from(!open),"consecutiveErrors":count}),
    ))
}
fn work(app: &App, cycle: &str, work: Work) -> Result<Answer> {
    let at = now_ms();
    let mut db = Connection::open_with_flags(
        &app.history,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    db.busy_timeout(Duration::from_millis(250))?;
    db.pragma_update(None, "foreign_keys", true)?;
    db.execute_batch("CREATE TABLE IF NOT EXISTS scan_task_outcomes(
       id INTEGER PRIMARY KEY AUTOINCREMENT,run_id INTEGER NOT NULL REFERENCES scan_runs(id) ON DELETE CASCADE,
       task_id INTEGER NOT NULL REFERENCES scan_tasks(id) ON DELETE CASCADE,attempt INTEGER NOT NULL DEFAULT 1,
       outcome TEXT NOT NULL CHECK(outcome IN('completed','skipped','not_found','rate_limited','upstream_error','schema_error')),
       detail TEXT,created_at INTEGER NOT NULL);
       CREATE INDEX IF NOT EXISTS idx_scan_task_outcomes_run_time ON scan_task_outcomes(run_id,created_at);
       CREATE UNIQUE INDEX IF NOT EXISTS idx_scan_runs_active_owner ON scan_runs(mode,cycle_id,owner) WHERE state='running';")?;
    match work {
        Work::Claim { owner } => {
            seasonal_scanner_prep::prepare(&mut db, &app.players, cycle, at)?;
            Ok(Answer::Success(claim(&mut db, cycle, &owner, now_ms())?))
        }
        Work::Outcome {
            run,
            task,
            owner,
            outcome,
            detail,
        } => report_outcome(
            &mut db,
            cycle,
            Outcome {
                run,
                task,
                owner: &owner,
                kind: &outcome,
                detail: detail.as_deref(),
            },
            at,
        ),
    }
}
async fn route(State(app): State<Arc<App>>, request: Request) -> Response {
    if !app.auth.allowed(&request) {
        return error(StatusCode::UNAUTHORIZED, "Unauthorized");
    }
    let config = config::Config::from_env();
    let Some(cycle) = config
        .cycle
        .as_deref()
        .filter(|cycle| config.ready(cycle, now_ms()))
    else {
        return error(StatusCode::NOT_FOUND, "Seasonal scanner unavailable");
    };
    if env::var("SEASONAL_COLLECTION_SOURCE").as_deref() == Ok("json_feed") {
        return error(StatusCode::NOT_FOUND, "Seasonal JSON feed owns collection");
    }
    let data = tokio::time::timeout(Duration::from_secs(2), to_bytes(request.into_body(), 8192))
        .await
        .ok()
        .and_then(std::result::Result::ok)
        .and_then(|bytes| {
            serde_json::from_slice::<Value>(
                bytes.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(&bytes),
            )
            .ok()
        });
    let Some(data) = data.filter(|v| v.is_object() || v.is_array()) else {
        return error(StatusCode::BAD_REQUEST, "Invalid JSON");
    };
    let request = match parse(cycle, data) {
        Ok(req) => req,
        Err((status, msg)) => return error(status, msg),
    };
    let Ok(permit) = app.concurrent.clone().try_acquire_owned() else {
        return error(
            StatusCode::SERVICE_UNAVAILABLE,
            "Operator queue unavailable",
        );
    };
    let cycle = cycle.to_owned();
    let result = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        work(&app, &cycle, request).ok()
    })
    .await;
    match result {
        Ok(Some(Answer::Success(data))) => result_json(StatusCode::OK, data),
        Ok(Some(Answer::Conflict)) => {
            error(StatusCode::CONFLICT, "Active Seasonal lease not found")
        }
        Ok(Some(Answer::LongDetail)) => {
            error(StatusCode::BAD_REQUEST, "outcome detail is too long")
        }
        _ => error(
            StatusCode::SERVICE_UNAVAILABLE,
            "Operator queue unavailable",
        ),
    }
}
async fn options() -> Response {
    let mut res = StatusCode::NO_CONTENT.into_response();
    res.headers_mut()
        .insert("allow", HeaderValue::from_static("OPTIONS, POST"));
    res
}
pub(crate) fn router() -> Router {
    Router::new()
        .route(
            PATH,
            post(route)
                .options(options)
                .fallback(http::method_not_allowed),
        )
        .route("/api/operator/seasonal/run/", any(http::trailing))
        .with_state(Arc::new(App {
            auth: Auth::new(),
            history: configured_path(
                &["PROGRESSION_SQLITE_PATH", "PROGRESSION_DB_PATH"],
                "/data/progression.db",
            ),
            players: configured_path(&["SQLITE_PATH"], "/data/players.db"),
            concurrent: Arc::new(Semaphore::new(2)),
        }))
}
