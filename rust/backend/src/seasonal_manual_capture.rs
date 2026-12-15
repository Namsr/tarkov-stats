use crate::{
    config, http, now_ms, seasonal_capture, seasonal_lifecycle, seasonal_linked,
    seasonal_wire::{Contract, Options},
    snapshot_normalization::Mode,
    snapshot_upstream::{self, Prepared},
    stored_profile_publication, tarkov_xp_reference,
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
use rusqlite::{Connection, OpenFlags, OptionalExtension, TransactionBehavior, params};
use serde_json::{Value, json};
use std::{
    env,
    error::Error,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use url::Url;
type Result<T> = std::result::Result<T, Box<dyn Error>>;
const PATH: &str = "/api/operator/seasonal/profile";
struct Operator {
    auth: Auth,
    history: PathBuf,
    players: PathBuf,
    source: Option<Source>,
    gate: Arc<Semaphore>,
}
struct Job {
    cycle: String,
    aid: i64,
    run: i64,
    task: i64,
    owner: String,
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum Task {
    Profile,
    Linked,
}
#[derive(Debug)]
struct LeaseLost;
impl std::fmt::Display for LeaseLost {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("active Seasonal capture lease not found")
    }
}
impl Error for LeaseLost {}
impl Job {
    fn kind(&self, db: &Connection) -> Result<Task> {
        let state=db.query_row("SELECT t.kind FROM scan_runs r JOIN scan_tasks t
            ON t.mode=r.mode AND t.cycle_id=r.cycle_id
          WHERE r.id=?1 AND r.owner=?2 AND r.mode='seasonal' AND r.cycle_id=?3 AND r.state='running'
           AND t.id=?4 AND t.aid=?5 AND t.state='leased' AND t.lease_owner=?2 AND t.leased_until>?6",
           params![self.run,self.owner,self.cycle,self.task,self.aid,now_ms()],|r|r.get::<_,String>(0)).optional()?;
        match state.as_deref() {
            Some("profile") => Ok(Task::Profile),
            Some("linked_pvp") => Ok(Task::Linked),
            _ => Err(LeaseLost.into()),
        }
    }
    fn guard(&self, db: &Connection, kind: Task) -> Result<()> {
        if self.kind(db)? != kind {
            return Err(LeaseLost.into());
        }
        Ok(())
    }
}
fn open(path: &Path, write: bool) -> rusqlite::Result<Connection> {
    let mode = if write {
        OpenFlags::SQLITE_OPEN_READ_WRITE
    } else {
        OpenFlags::SQLITE_OPEN_READ_ONLY
    };
    let db = Connection::open_with_flags(path, mode | OpenFlags::SQLITE_OPEN_NO_MUTEX)?;
    db.busy_timeout(Duration::from_millis(250))?;
    Ok(db)
}
fn result_http(status: StatusCode, value: Value) -> Response {
    let mut res = (status, Json(value)).into_response();
    res.headers_mut()
        .insert("cache-control", HeaderValue::from_static("no-store"));
    res.headers_mut()
        .insert("referrer-policy", HeaderValue::from_static("no-referrer"));
    res
}
fn error(status: StatusCode, message: &str) -> Response {
    result_http(status, json!({"error":message}))
}
fn default_failure() -> Response {
    error(StatusCode::SERVICE_UNAVAILABLE, "Seasonal capture failed")
}
fn denied() -> Response {
    error(StatusCode::CONFLICT, "Active Seasonal lease not found")
}
fn id(value: &Value, key: &str) -> Option<i64> {
    tarkov_profile_parser::number(value.get(key)?)
        .filter(|n| n.fract() == 0.0 && (1.0..=9_007_199_254_740_991.0).contains(n))
        .map(|n| n as i64)
}
use crate::tarkov_profile_parser;
pub(crate) fn options(cycle: &str, config: &config::Config) -> Option<Options> {
    let start = config.cycle_starts_at(cycle)?;
    let end = env::var("SEASONAL_ENDS_AT")
        .ok()
        .and_then(|x| config::timestamp(&x));
    let template = env::var("SEASONAL_PROFILE_URL_TEMPLATE").ok()?;
    let effective = Url::parse(
        &template
            .replace("{mode}", "pvp-season")
            .replace("{aid}", "1"),
    )
    .ok()?;
    let contract = if effective.path() == "/pvp-season/1.json"
        && effective.query().is_none()
        && effective.fragment().is_none()
    {
        Contract::DirectProfile
    } else {
        match env::var("SEASONAL_UPSTREAM_CONTRACT").ok()?.as_str() {
            "game_mode" => Contract::GameMode,
            "profile_section" => Contract::ProfileSection,
            "direct_profile" => Contract::DirectProfile,
            _ => return None,
        }
    };
    Some(Options::collector(cycle.to_owned(), start, end, contract))
}
async fn lookup(state: Arc<Operator>, job: Arc<Job>) -> Option<Option<Task>> {
    tokio::task::spawn_blocking(move || match open(&state.history, false) {
        Ok(db) => match job.kind(&db) {
            Ok(task) => Some(Some(task)),
            Err(error) if error.is::<LeaseLost>() => Some(None),
            Err(_) => None,
        },
        Err(_) => None,
    })
    .await
    .ok()
    .flatten()
}
fn write_profile(state: &Operator, job: &Job, profile: &Value, options: &Options) -> Result<Value> {
    let hours = seasonal_lifecycle::trusted(&state.players, job.aid)
        .ok()
        .flatten();
    let fence = |db: &Connection| job.guard(db, Task::Profile);
    seasonal_capture::store(
        &state.history,
        profile,
        options,
        job.aid,
        1,
        now_ms(),
        Some(seasonal_capture::Lifecycle {
            hours,
            fence: Some(&fence),
            finish: None,
        }),
    )
}
fn write_linked(state: &Operator, job: &Job, profile: &serde_json::value::RawValue) -> Result<()> {
    let at = now_ms();
    let packet = format!(r#"{{"profile":{},"capturedAt":{at}}}"#, profile.get());
    let snapshot = match snapshot_upstream::prepare_with_levels(
        packet.as_bytes(),
        job.aid,
        Mode::Regular,
        1,
        tarkov_xp_reference::fallback(),
    )? {
        Prepared::Snapshot(input) => input,
        Prepared::Unchanged(_) => return Err("Regular payload has no fresh version".into()),
    };
    let hours = snapshot
        .stats
        .get("hoursPlayed")
        .and_then(Value::as_f64)
        .ok_or("missing Regular hours")?;
    let mut db = open(&state.history, true)?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    job.guard(&tx, Task::Linked)?;
    let public = stored_profile_publication::write(&state.players, Mode::Regular, &snapshot, at)?;
    if public.state == "excluded" {
        return Err(LeaseLost.into());
    }
    // The public projection and Seasonal history use different SQLite files.
    // Hold the active Seasonal lease while publishing; if the later commit
    // fails, repeating the versioned public upsert is safe.
    seasonal_linked::record_locked(
        &tx,
        &job.cycle,
        job.aid,
        seasonal_linked::Linked {
            hours,
            achievement_ids: snapshot.achievement_ids,
            version: Some(snapshot.upstream_updated_at),
        },
        at,
    )?;
    tx.commit()?;
    Ok(())
}
async fn handle_profile(
    state: Arc<Operator>,
    job: Arc<Job>,
    raw: Value,
    options: Options,
    permit: OwnedSemaphorePermit,
) -> Response {
    let work = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        match write_profile(&state, &job, &raw, &options) {
            Ok(result) => Some(Ok(result)),
            Err(e) if e.is::<LeaseLost>() => Some(Err(())),
            Err(_) => None,
        }
    })
    .await;
    match work {
        Ok(Some(Err(()))) => denied(),
        Ok(Some(Ok(value))) if value["ok"] == true => {
            result_http(StatusCode::OK, json!({"state":value["capture"]["status"]}))
        }
        Ok(Some(Ok(value)))
            if matches!(
                value["code"].as_str(),
                Some("cycle_unavailable" | "cycle_changed")
            ) =>
        {
            default_failure()
        }
        Ok(Some(Ok(_))) => error(StatusCode::CONFLICT, "Invalid Seasonal profile"),
        _ => default_failure(),
    }
}
async fn handle_linked(
    state: Arc<Operator>,
    job: Arc<Job>,
    permit: OwnedSemaphorePermit,
) -> Response {
    let Some(source) = state.source.as_ref() else {
        return default_failure();
    };
    let address = source.url_mode(Mode::Regular, job.aid);
    let raw = match tracked_profile_sync::fetch(&source.client, &address).await {
        Ok(Profile::Missing) => {
            return error(StatusCode::CONFLICT, "PvP profile is not cached yet");
        }
        Ok(Profile::Found(raw)) => raw,
        Err(_) => return default_failure(),
    };
    // Keep identity-mismatch status separate from storage failures.
    let aid = serde_json::from_str::<Value>(raw.get())
        .ok()
        .and_then(|x| id(&x, "aid"));
    if aid != Some(job.aid) {
        return error(StatusCode::CONFLICT, "PvP profile account mismatch");
    }
    let result = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        match write_linked(&state, &job, &raw) {
            Ok(()) => Some(true),
            Err(e) if e.is::<LeaseLost>() => Some(false),
            Err(_) => None,
        }
    })
    .await;
    match result {
        Ok(Some(true)) => result_http(StatusCode::OK, json!({"state":"linked_pvp"})),
        Ok(Some(false)) => denied(),
        _ => default_failure(),
    }
}
async fn route(State(state): State<Arc<Operator>>, request: Request) -> Response {
    if !state.auth.allowed(&request) {
        return error(StatusCode::UNAUTHORIZED, "Unauthorized");
    }
    let config = config::Config::from_env();
    let Some(cycle) = config
        .cycle
        .as_deref()
        .filter(|c| config.ready(c, now_ms()))
    else {
        return error(StatusCode::NOT_FOUND, "Seasonal capture unavailable");
    };
    if env::var("SEASONAL_COLLECTION_SOURCE").as_deref() == Ok("json_feed") {
        return error(StatusCode::NOT_FOUND, "Seasonal JSON feed owns collection");
    }
    let data = tokio::time::timeout(
        Duration::from_secs(4),
        to_bytes(request.into_body(), 8 * 1024 * 1024),
    )
    .await
    .ok()
    .and_then(std::result::Result::ok)
    .and_then(|body| serde_json::from_slice::<Value>(&body).ok());
    let Some(mut data) = data else {
        return error(StatusCode::BAD_REQUEST, "Invalid Seasonal capture");
    };
    let (Some(aid), true) = (id(&data, "aid"), data["cycleId"] == cycle) else {
        return error(StatusCode::BAD_REQUEST, "Invalid Seasonal capture");
    };
    let (Some(run), Some(task), Some(owner)) = (
        id(&data, "runId"),
        id(&data, "taskId"),
        data["owner"].as_str().filter(|s| !s.is_empty()),
    ) else {
        return denied();
    };
    let Ok(permit) = state.gate.clone().try_acquire_owned() else {
        return default_failure();
    };
    let job = Arc::new(Job {
        cycle: cycle.to_owned(),
        aid,
        run,
        task,
        owner: owner.to_owned(),
    });
    match lookup(state.clone(), job.clone()).await {
        None => default_failure(),
        Some(None) => denied(),
        Some(Some(Task::Profile)) => {
            let Some(options) = options(cycle, &config) else {
                return default_failure();
            };
            let raw = data
                .get_mut("profile")
                .map(Value::take)
                .unwrap_or(Value::Null);
            handle_profile(state, job, raw, options, permit).await
        }
        Some(Some(Task::Linked)) => handle_linked(state, job, permit).await,
    }
}
async fn handles_options() -> Response {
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
                .options(handles_options)
                .fallback(http::method_not_allowed),
        )
        .route("/api/operator/seasonal/profile/", any(http::trailing))
        .with_state(Arc::new(Operator {
            auth: Auth::new(),
            history: configured_path(
                &["PROGRESSION_SQLITE_PATH", "PROGRESSION_DB_PATH"],
                "/data/progression.db",
            ),
            players: configured_path(&["SQLITE_PATH"], "/data/players.db"),
            source: Source::connect(),
            gate: Arc::new(Semaphore::new(3)),
        }))
}
