use crate::{
    arena_capture,
    arena_normalized_writer::LeaseLost,
    http, now_ms,
    snapshot_normalization::Mode,
    tarkov_profile_parser::{self, Level},
    tarkov_xp_reference,
    tracked_profile_sync::{self, Job, Profile},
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
use serde_json::{Value, json};
use std::{
    error::Error,
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::sync::{Mutex, Semaphore};
const ROUTE: &str = "/api/operator/profile-refresh/sync";
const MAX_SAFE: f64 = 9_007_199_254_740_991.0;

#[derive(Clone, Copy)]
enum Kind {
    Persistent(Mode),
    Arena,
}
struct Query {
    kind: Kind,
    aid: i64,
    version: i64,
}
struct Reference {
    until: Instant,
    levels: Arc<[Level]>,
}
struct Operator {
    auth: Auth,
    source: Option<Source>,
    players: PathBuf,
    progression: PathBuf,
    gate: Arc<Semaphore>,
    levels: Mutex<Option<Reference>>,
}
#[derive(Clone, Copy)]
enum Fault {
    Failed,
    LostLease,
}
fn fault(error: Box<dyn Error>) -> Fault {
    if error.is::<LeaseLost>() {
        Fault::LostLease
    } else {
        Fault::Failed
    }
}
fn respond(status: StatusCode, data: Value) -> Response {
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
    respond(status, json!({"error":message}))
}
fn failed() -> Response {
    error(
        StatusCode::SERVICE_UNAVAILABLE,
        "Tracked profile sync failed",
    )
}
fn lost() -> Response {
    respond(StatusCode::CONFLICT, json!({"state":"stale"}))
}
fn interpret(value: Value) -> Option<Query> {
    let value = value.as_object()?;
    let kind = match value.get("mode").filter(|v| !v.is_null()) {
        None => Kind::Persistent(Mode::Regular),
        Some(v) => match v.as_str()? {
            "regular" => Kind::Persistent(Mode::Regular),
            "pve" => Kind::Persistent(Mode::Pve),
            "arena" => Kind::Arena,
            _ => return None,
        },
    };
    let integer = |field| {
        tarkov_profile_parser::number(value.get(field)?)
            .filter(|n| n.fract() == 0.0 && (1.0..=MAX_SAFE).contains(n))
    };
    let aid = integer("aid")? as i64;
    let version = tarkov_profile_parser::profile_updated_at(&json!(integer("expectedUpdatedAt")?))?;
    Some(Query { kind, aid, version })
}
async fn parse(request: Request) -> Result<Query, &'static str> {
    let bytes = tokio::time::timeout(Duration::from_secs(2), to_bytes(request.into_body(), 8192))
        .await
        .ok()
        .and_then(Result::ok)
        .ok_or("Invalid JSON")?;
    let body = serde_json::from_slice(bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(&bytes))
        .map_err(|_| "Invalid JSON")?;
    interpret(body).ok_or("Invalid sync payload")
}
impl Operator {
    async fn levels_for(&self, source: &Source) -> Arc<[Level]> {
        // Keep only one validated publication for all Regular/PvE operators.
        let mut cell = self.levels.lock().await;
        if let Some(current) = cell.as_ref().filter(|v| Instant::now() < v.until) {
            return current.levels.clone();
        }
        let (levels, ttl) =
            match tarkov_xp_reference::load_at(&source.client, &source.levels_url()).await {
                Ok(levels) => (Arc::from(levels), Duration::from_secs(6 * 3600)),
                Err(_) => (
                    Arc::from(tarkov_xp_reference::fallback()),
                    Duration::from_secs(60),
                ),
            };
        *cell = Some(Reference {
            until: Instant::now() + ttl,
            levels: Arc::clone(&levels),
        });
        levels
    }
}
fn translate(kind: Kind, data: Value) -> Response {
    if let Some(actual) = data.get("actualUpdatedAt") {
        return respond(
            StatusCode::CONFLICT,
            json!({"state":"stale","actualUpdatedAt":actual}),
        );
    }
    let version = &data["profileUpdatedAt"];
    let result = match kind {
        Kind::Arena => json!({"state":"updated","profileUpdatedAt":version,"schemaVersion":5}),
        Kind::Persistent(_) => {
            let mut value = json!({"state":data["state"],"profileUpdatedAt":version});
            if let Some(skill) = data.get("lastSkillAccess") {
                value["lastSkillAccess"] = skill.clone();
            }
            value
        }
    };
    respond(StatusCode::OK, result)
}
async fn route(State(state): State<Arc<Operator>>, request: Request) -> Response {
    if !state.auth.allowed(&request) {
        return error(StatusCode::UNAUTHORIZED, "Unauthorized");
    }
    let lease = request
        .headers()
        .get("x-profile-refresh-run-id")
        .map(|x| x.to_str().ok().map(str::to_owned));
    let query = match parse(request).await {
        Ok(query) => query,
        Err(message) => return error(StatusCode::BAD_REQUEST, message),
    };
    let Some(source) = &state.source else {
        return failed();
    };
    let Ok(permit) = state.gate.clone().try_acquire_owned() else {
        return failed();
    };
    let arena_job = if matches!(query.kind, Kind::Arena) {
        let lease = match lease {
            Some(None) => return lost(),
            value => value.flatten().filter(|v| !v.is_empty()),
        };
        let candidate = Arc::new(arena_capture::Job {
            db: state.players.clone(),
            aid: query.aid,
            expected: query.version,
            at: now_ms(),
            lease,
        });
        if candidate.lease.is_some() {
            let job = candidate.clone();
            match tokio::task::spawn_blocking(move || {
                arena_capture::check_lease(&job).map_err(fault)
            })
            .await
            {
                Ok(Ok(())) => {}
                Ok(Err(Fault::LostLease)) => return lost(),
                _ => return failed(),
            }
        }
        Some(candidate)
    } else {
        None
    };
    let url = match query.kind {
        Kind::Arena => source.arena_url(query.aid),
        Kind::Persistent(mode) => source.url_mode(mode, query.aid),
    };
    let raw = match tracked_profile_sync::fetch(&source.client, &url).await {
        Ok(Profile::Found(profile)) => profile,
        Ok(Profile::Missing) => {
            return respond(StatusCode::NOT_FOUND, json!({"state":"not_found"}));
        }
        Err(_) => return failed(),
    };
    let worked = match query.kind {
        Kind::Arena => {
            let mut job = (*arena_job.expect("validated Arena capture parameters")).clone();
            job.at = now_ms();
            tokio::task::spawn_blocking(move || {
                let _permit = permit;
                arena_capture::store(&job, raw.get().as_bytes()).map_err(fault)
            })
            .await
        }
        Kind::Persistent(mode) => {
            let levels = state.levels_for(source).await;
            let job = Job {
                progression: state.progression.clone(),
                players: state.players.clone(),
                mode,
                aid: query.aid,
                expected: query.version,
            };
            tokio::task::spawn_blocking(move || {
                let _permit = permit;
                tracked_profile_sync::sync_raw_with_levels(&job, &raw, &levels).map_err(fault)
            })
            .await
        }
    };
    match worked {
        Ok(Ok(data)) => translate(query.kind, data),
        Ok(Err(Fault::LostLease)) => lost(),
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
            ROUTE,
            post(route)
                .options(options)
                .fallback(http::method_not_allowed),
        )
        .route("/api/operator/profile-refresh/sync/", any(http::trailing))
        .with_state(Arc::new(Operator {
            auth: Auth::new(),
            source: Source::connect(),
            players: configured_path(&["SQLITE_PATH"], "/data/players.db"),
            progression: configured_path(
                &["PROGRESSION_SQLITE_PATH", "PROGRESSION_DB_PATH"],
                "/data/progression.db",
            ),
            gate: Arc::new(Semaphore::new(4)),
            levels: Mutex::new(None),
        }))
}
