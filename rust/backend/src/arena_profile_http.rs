//! Native Arena branch of the public profile API. Other modes are not routed
//! through this opt-in service until they have an equivalent native handler.
use crate::{
    arena::{self, Limiter},
    arena_capture, arena_profile_read, arena_risk_native, config,
    http::{self, App},
    leaderboard::preview::rating,
    now_ms,
    progression_timeline::stats_json,
    seasonal_capture_drain::Drain,
    tarkov_profile_parser,
    tracked_profile_sync::{self, Profile},
    tracked_pve_http::{Source, configured_path},
};
use axum::{
    Json, Router,
    extract::{RawQuery, State},
    http::{HeaderMap, HeaderValue, StatusCode},
    response::{IntoResponse, Response},
    routing::{any, get},
};
use rusqlite::{Connection, OpenFlags, OptionalExtension};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    env,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::sync::{Semaphore, watch};

const PATH: &str = "/api/player/profile";
const RISK_TTL: i64 = 5 * 60 * 60_000;
type Flights = HashMap<(i64, bool), watch::Receiver<Option<Arc<Upstream>>>>;
type RiskFlights = HashMap<(i64, i64), watch::Receiver<Option<Arc<Value>>>>;
struct Service {
    app: Arc<App>,
    arena_write_drain: Option<Drain>,
    regular_enabled: bool,
    pve_enabled: bool,
    regular: Option<Arc<crate::regular_profile_http::Service>>,
    seasonal: Option<Arc<crate::seasonal_profile_http::Service>>,
    db: PathBuf,
    source: Option<Source>,
    trusted: String,
    limit: Mutex<Limiter>,
    reads: Arc<Semaphore>,
    network: Arc<Semaphore>,
    risk_gate: Arc<Semaphore>,
    flights: Mutex<Flights>,
    risk_flights: Mutex<RiskFlights>,
    background_risk: Mutex<HashSet<(i64, i64)>>,
}
#[derive(Default)]
struct Stored {
    arena: Option<Value>,
    legacy: Option<Legacy>,
    risk: Option<Value>,
}
struct Legacy {
    stats: Value,
    achievement_ids: Vec<String>,
    fetched: Option<i64>,
}
enum Upstream {
    Missing,
    Loaded { raw: Value, saved: Stored },
    Unavailable,
}
pub(crate) struct Reply {
    pub(crate) status: StatusCode,
    pub(crate) data: Value,
    pub(crate) public: bool,
    pub(crate) source: &'static str,
}
impl Reply {
    fn error(status: StatusCode, message: &str) -> Self {
        Self {
            status,
            data: json!({"error":message}),
            public: false,
            source: "",
        }
    }
    pub(crate) fn success(data: Value, public: bool, source: &'static str) -> Self {
        Self {
            status: StatusCode::OK,
            data,
            public,
            source,
        }
    }
}
pub(crate) fn router(
    app: Arc<App>,
    arena_write_drain: Option<Drain>,
    regular_enabled: bool,
    pve_enabled: bool,
    regular: Option<Arc<crate::regular_profile_http::Service>>,
    seasonal: Option<Arc<crate::seasonal_profile_http::Service>>,
) -> Router {
    Router::new()
        .route(
            PATH,
            get(respond)
                .options(http::options)
                .fallback(http::method_not_allowed),
        )
        .route("/api/player/profile/", any(http::trailing))
        .with_state(Arc::new(Service {
            app,
            arena_write_drain,
            regular_enabled,
            pve_enabled,
            regular,
            seasonal,
            db: configured_path(&["SQLITE_PATH"], "/data/players.db"),
            source: Source::connect(),
            trusted: config::trusted_ip_header(env::var("TRUSTED_IP_HEADER").ok().as_deref()),
            limit: Mutex::default(),
            reads: Arc::new(Semaphore::new(8)),
            network: Arc::new(Semaphore::new(4)),
            risk_gate: Arc::new(Semaphore::new(4)),
            flights: Mutex::default(),
            risk_flights: Mutex::default(),
            background_risk: Mutex::default(),
        }))
}
fn legacy(db: &Connection, aid: i64) -> rusqlite::Result<Option<Legacy>> {
    let row=db.query_row("SELECT CASE WHEN length(CAST(stats_json AS BLOB))<=12582912 THEN stats_json END,
      CASE WHEN achievements IS NULL THEN '[]' WHEN length(CAST(achievements AS BLOB))<=262144 THEN achievements END,fetched_at
      FROM mode_players WHERE mode='arena' AND aid=?1",[aid],|r|{
        Ok((r.get::<_,Option<String>>(0)?,r.get::<_,Option<String>>(1)?,r.get::<_,Option<i64>>(2)?))
    }).optional()?;
    Ok(row.and_then(|(raw, ach, fetched)| {
        let stats = stats_json::decode(&raw?)?;
        stats.get("nickname")?.as_str()?;
        let ids = serde_json::from_str::<Value>(&ach?).ok()?;
        let achievement_ids = ids
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|v| v.as_str().map(str::to_owned))
            .collect();
        Some(Legacy {
            stats: Value::Object(stats),
            achievement_ids,
            fetched,
        })
    }))
}
fn stored_risk(db: &Connection, aid: i64) -> Option<Value> {
    db.query_row("SELECT risk_json FROM arena_risk_evaluations WHERE aid=?1 AND length(CAST(risk_json AS BLOB))<=1048576",
        [aid],|row| {
            let Some(risk)=row.get_ref(0)?.as_str().ok().and_then(|raw|serde_json::from_str::<Value>(raw).ok()) else{return Ok(None);};
            Ok((risk["aid"].as_f64()==Some(aid as f64)).then_some(risk))
        }).optional().ok().flatten().flatten()
}
fn stored(path: &Path, aid: i64) -> rusqlite::Result<Stored> {
    let mut db = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    db.busy_timeout(Duration::from_millis(250))?;
    let tx = db.transaction()?;
    let arena = arena_profile_read::read(&tx, aid)?;
    let legacy = if arena.is_none() {
        legacy(&tx, aid)?
    } else {
        None
    };
    let risk = if arena.is_some() {
        stored_risk(&tx, aid)
    } else {
        None
    };
    tx.commit()?;
    Ok(Stored {
        arena,
        legacy,
        risk,
    })
}
fn fresh(risk: &Value, upstream: Option<f64>) -> bool {
    risk["version"]["calculation"].as_i64() == Some(arena_risk_native::CALCULATION_VERSION)
        && risk["version"]["parser"].as_f64() == Some(arena::PARSER_VERSION as f64)
        && upstream.is_none_or(|upstream| {
            risk["version"]["upstream"]
                .as_f64()
                .or_else(|| risk["freshness"]["profileUpdatedAt"].as_f64())
                .is_some_and(|version| version >= upstream)
        })
        && risk["freshness"]["evaluatedAt"]
            .as_f64()
            .is_some_and(|at| now_ms() as f64 - at < RISK_TTL as f64)
}
async fn stored_read(state: &Arc<Service>, aid: i64) -> Option<Stored> {
    let permit = state.reads.clone().try_acquire_owned().ok()?;
    let path = state.db.clone();
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        stored(&path, aid)
    })
    .await
    .ok()?
    .ok()
}
async fn fetch_and_capture(state: &Arc<Service>, aid: i64, force: bool) -> Upstream {
    let Some(source) = state.source.as_ref() else {
        return Upstream::Unavailable;
    };
    let url = source.arena_url(aid);
    let response = if force {
        tracked_profile_sync::fetch(&source.client, &url).await
    } else {
        tracked_profile_sync::fetch_cached(&source.client, &url).await
    };
    let raw = match response {
        Ok(Profile::Missing) => return Upstream::Missing,
        Ok(Profile::Found(value)) => value,
        Err(_) => return Upstream::Unavailable,
    };
    let Ok(data) = serde_json::from_str::<Value>(raw.get()) else {
        return Upstream::Unavailable;
    };
    if tarkov_profile_parser::number(&data["aid"]) != Some(aid as f64) {
        return Upstream::Unavailable;
    }
    let Some(expected) = tarkov_profile_parser::profile_updated_at(&data["updated"]) else {
        return Upstream::Unavailable;
    };
    let Ok(permit) = state.reads.clone().try_acquire_owned() else {
        return Upstream::Unavailable;
    };
    let path = state.db.clone();
    let Some(result) = state.arena_write_drain.as_ref().and_then(|drain| {
        drain.spawn(move |reply| {
            let _permit = permit;
            let job = arena_capture::Job {
                db: path.clone(),
                aid,
                expected,
                at: now_ms(),
                lease: None,
            };
            let (saved, complete) =
                match arena_capture::store_with_receipt(&job, raw.get().as_bytes()) {
                    Ok((outcome, complete)) => (
                        matches!(outcome["state"].as_str(), Some("updated" | "unchanged"))
                            .then(|| stored(&path, aid).ok().filter(|read| read.arena.is_some()))
                            .flatten(),
                        complete,
                    ),
                    Err(_) => (None, false),
                };
            let _ = reply.send(saved);
            complete
        })
    }) else {
        return Upstream::Unavailable;
    };
    match result.await.ok().flatten() {
        Some(saved) => Upstream::Loaded { raw: data, saved },
        None => Upstream::Unavailable,
    }
}
async fn upstream(state: &Arc<Service>, aid: i64, force: bool) -> Arc<Upstream> {
    let key = (aid, force);
    let mut wait = {
        let mut flights = state.flights.lock().unwrap();
        if let Some(wait) = flights.get(&key) {
            wait.clone()
        } else {
            let Ok(permit) = state.network.clone().try_acquire_owned() else {
                return Arc::new(Upstream::Unavailable);
            };
            let (done, wait) = watch::channel(None);
            flights.insert(key, wait.clone());
            let owner = state.clone();
            tokio::spawn(async move {
                let _permit = permit;
                let output = Arc::new(fetch_and_capture(&owner, aid, force).await);
                done.send_replace(Some(output));
                owner.flights.lock().unwrap().remove(&key);
            });
            wait
        }
    };
    loop {
        if let Some(value) = wait.borrow_and_update().clone() {
            return value;
        }
        if wait.changed().await.is_err() {
            return Arc::new(Upstream::Unavailable);
        }
    }
}
fn revision(arena: &Value) -> i64 {
    arena["profileUpdatedAt"].as_f64().unwrap_or_default() as i64
}
async fn persist_risk(drain: &Drain, target: PathBuf, saved: Value) {
    if let Some(done) = drain.spawn(move |reply| {
        let complete = arena_risk_native::publish(&target, &saved).is_ok();
        let _ = reply.send(());
        complete
    }) {
        let _ = done.await;
    }
}
async fn risk_once(state: &Arc<Service>, aid: i64, version: i64) -> Value {
    let Ok(result) = state
        .app
        .cache
        .compute_uncached(json!({"kind":"arena_risk","args":[aid,now_ms()]}))
        .await
    else {
        return Value::Null;
    };
    let risk = result.value;
    if risk["version"]["upstream"].as_f64() != Some(version as f64) {
        return Value::Null;
    }
    // Display stays available if a currently valid verdict cannot be saved
    // or write admission is closed during shutdown.
    if let Some(drain) = &state.arena_write_drain {
        persist_risk(drain, state.db.clone(), risk.clone()).await;
    }
    risk
}
async fn compute_risk(state: &Arc<Service>, aid: i64, version: i64) -> Value {
    let key = (aid, version);
    let mut wait = {
        let mut flights = state.risk_flights.lock().unwrap();
        if let Some(wait) = flights.get(&key) {
            wait.clone()
        } else {
            let Ok(permit) = state.risk_gate.clone().try_acquire_owned() else {
                return Value::Null;
            };
            let (done, wait) = watch::channel(None);
            let owner = state.clone();
            flights.insert(key, wait.clone());
            tokio::spawn(async move {
                let _permit = permit;
                let output = Arc::new(risk_once(&owner, aid, version).await);
                done.send_replace(Some(output));
                owner.risk_flights.lock().unwrap().remove(&key);
            });
            wait
        }
    };
    loop {
        if let Some(value) = wait.borrow_and_update().clone() {
            return Arc::unwrap_or_clone(value);
        }
        if wait.changed().await.is_err() {
            return Value::Null;
        }
    }
}
fn schedule_risk(state: &Arc<Service>, aid: i64, version: i64) {
    if !state.background_risk.lock().unwrap().insert((aid, version)) {
        return;
    }
    let bg = state.clone();
    tokio::spawn(async move {
        let _ = compute_risk(&bg, aid, version).await;
        bg.background_risk.lock().unwrap().remove(&(aid, version));
    });
}
fn schedule_refresh(state: &Arc<Service>, aid: i64) {
    let bg = state.clone();
    tokio::spawn(async move {
        if let Upstream::Loaded { saved, .. } = &*upstream(&bg, aid, true).await
            && let Some(arena) = saved.arena.as_ref()
        {
            schedule_risk(&bg, aid, revision(arena));
        }
    });
}
fn legacy_reply(old: &Legacy, aid: i64, force: bool) -> Reply {
    let version = old.stats["profileUpdatedAt"]
        .as_f64()
        .or_else(|| {
            old.stats["profileUpdatedAt"]
                .as_str()
                .and_then(arena::number)
        })
        .filter(|value| *value != 0.);
    Reply::success(
        json!({"profile":null,"stats":old.stats,"achievementIds":old.achievement_ids,
      "arena":null,"arenaStatus":"legacy_incomplete","risk":null,"identity":identity(aid),"profileUpdatedAt":version,
      "capture":{"inserted":false,"status":if force { "refresh_failed" } else { "legacy_incomplete" }},
      "freshness":{"fetchedAt":old.fetched,"profileUpdatedAt":version}}),
        !force,
        "stored",
    )
}
fn identity(aid: i64) -> Value {
    json!({"aid":aid,"mode":"arena","cycleId":"persistent"})
}
fn normalized(
    arena: &Value,
    raw: &Value,
    risk: Value,
    aid: i64,
    phase: &str,
    public: bool,
) -> Reply {
    let version = arena["profileUpdatedAt"]
        .as_f64()
        .filter(|value| *value != 0.);
    Reply::success(
        json!({"profile":raw,"arena":arena,"tsRating":rating::full_profile(arena),"risk":risk,
      "identity":identity(aid),"profileUpdatedAt":version,"capture":{"inserted":phase=="updated","status":phase},
      "freshness":{"fetchedAt":arena["fetchedAt"],"profileUpdatedAt":version}}),
        public,
        if raw.is_null() { "stored" } else { "upstream" },
    )
}
fn unavailable(aid: i64) -> Reply {
    Reply {
        status: StatusCode::SERVICE_UNAVAILABLE,
        data: json!({"error":"Failed to load Arena profile","identity":identity(aid)}),
        public: false,
        source: "",
    }
}
#[derive(Default)]
pub(crate) struct Phases {
    pub(crate) store: Option<u64>,
    pub(crate) profile: Option<u64>,
    pub(crate) risk: Option<u64>,
    pub(crate) store_queue: Option<u64>,
    pub(crate) store_worker: Option<u64>,
    pub(crate) enrichment: Option<u64>,
    pub(crate) baseline: Option<u64>,
    pub(crate) metadata: Option<u64>,
    pub(crate) mastery: Option<u64>,
    pub(crate) seasonal_cycle: Option<String>,
    pub(crate) failure: Option<(&'static str, &'static str)>,
}
fn elapsed(started: Instant) -> u64 {
    started.elapsed().as_millis() as u64
}
async fn profile(
    state: &Arc<Service>,
    aid: i64,
    force: bool,
    wait: bool,
    phases: &mut Phases,
) -> Reply {
    let started = Instant::now();
    let saved = stored_read(state, aid).await;
    phases.store = Some(elapsed(started));
    let Some(saved) = saved else {
        return unavailable(aid);
    };
    if let Some(arena) = saved.arena.as_ref().filter(|_| !force || !wait) {
        if force {
            schedule_refresh(state, aid);
        }
        let risk = saved
            .risk
            .filter(|risk| fresh(risk, arena["profileUpdatedAt"].as_f64()))
            .unwrap_or_default();
        if risk.is_null() {
            schedule_risk(state, aid, revision(arena));
        }
        return normalized(arena, &Value::Null, risk, aid, "stored", !force);
    }
    if let Some(old) = saved.legacy.as_ref().filter(|_| !force) {
        return legacy_reply(old, aid, false);
    }
    let started = Instant::now();
    let received = upstream(state, aid, force).await;
    phases.profile = Some(elapsed(started));
    match &*received {
        Upstream::Loaded { raw, saved } => {
            let Some(arena) = saved.arena.as_ref() else {
                return unavailable(aid);
            };
            let started = Instant::now();
            let risk = compute_risk(state, aid, revision(arena)).await;
            phases.risk = Some(elapsed(started));
            normalized(arena, raw, risk, aid, "updated", !force)
        }
        Upstream::Missing => {
            if let Some(arena) = saved.arena.as_ref() {
                let started = Instant::now();
                let risk = compute_risk(state, aid, revision(arena)).await;
                phases.risk = Some(elapsed(started));
                return normalized(arena, &Value::Null, risk, aid, "refresh_failed", false);
            }
            if let Some(old) = saved.legacy.as_ref() {
                return legacy_reply(old, aid, force);
            }
            Reply {
                status: StatusCode::NOT_FOUND,
                data: json!({"identity":identity(aid),"code":"mode_profile_unavailable",
                "error":"Arena profile is not available in the public cache"}),
                public: false,
                source: "upstream",
            }
        }
        Upstream::Unavailable => {
            if let Some(arena) = saved.arena.as_ref() {
                return normalized(
                    arena,
                    &Value::Null,
                    saved.risk.unwrap_or_default(),
                    aid,
                    "refresh_failed",
                    false,
                );
            }
            if let Some(old) = saved.legacy.as_ref() {
                return legacy_reply(old, aid, force);
            }
            unavailable(aid)
        }
    }
}
async fn respond(
    State(state): State<Arc<Service>>,
    RawQuery(raw): RawQuery,
    headers: HeaderMap,
) -> Response {
    let started = Instant::now();
    let params = config::query(raw.as_deref().unwrap_or(""));
    let get = |key| params.get(key).map(String::as_str);
    let aid = get("aid").and_then(config::player_id);
    let mode = get("mode").filter(|s| !s.is_empty()).unwrap_or("regular");
    let force = get("refresh") == Some("1");
    let ip = headers
        .get(&state.trusted)
        .and_then(|value| value.to_str().ok())
        .map(config::trim)
        .filter(|value| !value.is_empty() && value.len() <= 128)
        .unwrap_or("unknown");
    let allowed = state.limit.lock().unwrap().allow_max(ip, now_ms(), 120);
    let mut phases = Phases::default();
    let reply = if !allowed {
        Reply::error(StatusCode::TOO_MANY_REQUESTS, "Rate limit exceeded")
    } else if aid.is_none() {
        Reply::error(
            StatusCode::BAD_REQUEST,
            "Invalid account ID. Paste a numeric id or a tarkov.dev profile link.",
        )
    } else if !matches!(mode, "regular" | "pve" | "arena" | "seasonal") {
        Reply::error(StatusCode::BAD_REQUEST, "Invalid game mode")
    } else if mode == "seasonal" {
        if let Some(seasonal) = &state.seasonal {
            match get("cycle")
                .and_then(config::cycle)
                .filter(|c| c != "persistent")
            {
                Some(cycle) => {
                    seasonal
                        .profile(
                            &cycle,
                            aid.unwrap(),
                            force,
                            get("allowStaleRisk") == Some("1"),
                            &mut phases,
                        )
                        .await
                }
                None => Reply::error(StatusCode::BAD_REQUEST, "Invalid or missing cycle"),
            }
        } else {
            Reply::error(
                StatusCode::SERVICE_UNAVAILABLE,
                "Native profile mode unavailable",
            )
        }
    } else if let Some(aid) = aid.filter(|_| {
        matches!(get("cycle"), None | Some(""))
            || get("cycle").map(config::trim) == Some("persistent")
    }) {
        let wait = get("wait") == Some("1");
        match mode {
            "arena" if state.arena_write_drain.is_some() => {
                profile(&state, aid, force, wait, &mut phases).await
            }
            "regular" if state.regular_enabled && state.regular.is_some() => {
                state
                    .regular
                    .as_ref()
                    .unwrap()
                    .profile(aid, force, wait, &mut phases)
                    .await
            }
            "pve" if state.pve_enabled && state.regular.is_some() => {
                state
                    .regular
                    .as_ref()
                    .unwrap()
                    .pve_profile(
                        aid,
                        force,
                        wait,
                        get("allowStaleRisk") == Some("1"),
                        &mut phases,
                    )
                    .await
            }
            _ => Reply::error(
                StatusCode::SERVICE_UNAVAILABLE,
                "Native profile mode unavailable",
            ),
        }
    } else {
        Reply::error(StatusCode::BAD_REQUEST, "Invalid or missing cycle")
    };
    let total = started.elapsed().as_millis() as u64;
    let outcome = match reply.status {
        StatusCode::TOO_MANY_REQUESTS => "rate_limited",
        StatusCode::NOT_FOUND => "not_found",
        value if value.is_success() => "success",
        value if value.is_client_error() => "invalid",
        _ => "error",
    };
    let mut event = json!({"event":"request_timing_v1","at":now_ms(),"pid":std::process::id(),"entry":"api","operation":"player_profile",
        "mode":matches!(mode,"arena"|"regular"|"pve"|"seasonal").then_some(mode),
        "host":headers.get("x-forwarded-host").or_else(||headers.get("host")).and_then(|host|host.to_str().ok()).and_then(arena::normalized_host),
        "aid":aid,"force":force,"source":reply.source,
        "store_read_ms":phases.store,"risk_ms":phases.risk,"profile_ms":phases.profile,
        "queue_ms":phases.store_queue,"worker_ms":phases.store_worker,"enrichment_ms":phases.enrichment,
        "baseline_ms":phases.baseline,"metadata_ms":phases.metadata,"mastery_ms":phases.mastery,
        "cache":if reply.source=="stored"{"hit"}else{"miss"},"outcome":outcome,"status":reply.status.as_u16(),"total_ms":total});
    if mode == "seasonal" {
        event["cycle"] = json!(phases.seasonal_cycle);
        event["request_id"] = json!(
            headers
                .get("x-request-id")
                .and_then(|v| v.to_str().ok())
                .filter(|v| http::uuid(v))
        );
    }
    if let Some((stage, code)) = phases.failure {
        event["failure_stage"] = json!(stage);
        event["error_code"] = json!(code);
    }
    state.app.storage.event(event.clone());
    if !reply.status.is_success() || total >= 1000 {
        crate::log_json(&event);
    }
    let mut response = (reply.status, Json(reply.data)).into_response();
    response.headers_mut().insert(
        "cache-control",
        HeaderValue::from_static(if reply.public {
            "public, max-age=60, stale-while-revalidate=300"
        } else {
            "no-store"
        }),
    );
    let timing = [
        ("storeread", phases.store),
        ("profile", phases.profile),
        ("risk", phases.risk),
        ("storequeue", phases.store_queue),
        ("storeworker", phases.store_worker),
        ("enrichment", phases.enrichment),
        ("baseline", phases.baseline),
        ("metadata", phases.metadata),
        ("mastery", phases.mastery),
        ("total", Some(total)),
    ]
    .into_iter()
    .filter_map(|(name, value)| value.map(|ms| format!("{name};dur={ms}")))
    .collect::<Vec<_>>();
    response.headers_mut().insert(
        "server-timing",
        HeaderValue::from_str(&timing.join(", ")).expect("numeric time"),
    );
    response
}

#[cfg(test)]
mod arena_write_drain_tests {
    use super::*;
    use std::{
        future::{Future, poll_fn},
        task::Poll,
    };
    use tokio::time::timeout;
    const LIMIT: Duration = Duration::from_secs(2);
    struct RiskFixture(PathBuf);
    impl RiskFixture {
        fn new() -> Self {
            use std::sync::atomic::{AtomicUsize, Ordering};
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            let path = std::env::temp_dir().join(format!(
                "arena-drain-risk-{}-{}-{}.db",
                std::process::id(),
                now_ms(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            let db = Connection::open(&path).unwrap();
            db.execute_batch("CREATE TABLE excluded_players(aid INTEGER PRIMARY KEY);
                CREATE TABLE arena_mode_stats(aid INTEGER,arena_mode TEXT,upstream_version INTEGER,parser_version INTEGER);
                CREATE TABLE arena_risk_evaluations(aid INTEGER PRIMARY KEY,upstream_version INTEGER,parser_version INTEGER,evaluated_at INTEGER,risk_json TEXT);").unwrap();
            db.execute(
                "INSERT INTO arena_mode_stats VALUES(1,'overall',10,?)",
                [arena::PARSER_VERSION as i64],
            )
            .unwrap();
            Self(path)
        }
        fn count(&self) -> i64 {
            Connection::open(&self.0)
                .unwrap()
                .query_row("SELECT COUNT(*) FROM arena_risk_evaluations", [], |row| {
                    row.get(0)
                })
                .unwrap()
        }
    }
    impl Drop for RiskFixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }
    fn risk() -> Value {
        json!({"aid":1,"version":{"upstream":10,"parser":arena::PARSER_VERSION},"freshness":{"evaluatedAt":11}})
    }

    #[tokio::test]
    async fn closed_arena_risk_gate_never_publishes_a_computed_result() {
        let fixture = RiskFixture::new();
        let drain = Drain::new();
        drain.close();
        persist_risk(&drain, fixture.0.clone(), risk()).await;
        assert_eq!(timeout(LIMIT, drain.wait()).await.unwrap(), 0);
        assert_eq!(fixture.count(), 0);
    }

    #[test]
    fn admitted_arena_risk_outlives_its_cancelled_waiter() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .max_blocking_threads(1)
            .build()
            .unwrap();
        runtime.block_on(async {
            let fixture = RiskFixture::new();
            let drain = Drain::new();
            let (release, hold) = std::sync::mpsc::channel();
            let (running, ready) = tokio::sync::oneshot::channel();
            let blocker = tokio::task::spawn_blocking(move || {
                running.send(()).unwrap();
                hold.recv_timeout(LIMIT).unwrap();
            });
            timeout(LIMIT, ready).await.unwrap().unwrap();
            let mut publish = Box::pin(persist_risk(&drain, fixture.0.clone(), risk()));
            // Put the actual writer behind a paused blocking-thread slot.
            poll_fn(|cx| {
                assert!(publish.as_mut().poll(cx).is_pending());
                Poll::Ready(())
            })
            .await;
            drop(publish);
            drain.close();
            assert!(
                timeout(Duration::from_millis(20), drain.wait())
                    .await
                    .is_err()
            );
            release.send(()).unwrap();
            blocker.await.unwrap();
            assert_eq!(timeout(LIMIT, drain.wait()).await.unwrap(), 0);
            assert_eq!(fixture.count(), 1);
        });
    }

    #[tokio::test]
    async fn arena_risk_sqlite_failure_is_incomplete_not_a_successful_drain() {
        let fixture = RiskFixture::new();
        Connection::open(&fixture.0).unwrap().execute_batch("CREATE TRIGGER fail BEFORE INSERT ON arena_risk_evaluations BEGIN SELECT RAISE(ABORT,'fixture');END;").unwrap();
        let drain = Drain::new();
        persist_risk(&drain, fixture.0.clone(), risk()).await;
        drain.close();
        assert_eq!(timeout(LIMIT, drain.wait()).await.unwrap(), 1);
        assert_eq!(fixture.count(), 0);
    }
}
