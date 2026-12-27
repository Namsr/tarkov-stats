//! Native public Seasonal profile. Normal capture is independent from the
//! operator lease endpoint and never borrows its authentication or privileges.
use crate::{
    arena_profile_http::{Phases, Reply},
    config::Config,
    http::App,
    now_ms, player_risk, profile_enrichment,
    reference::Reference,
    seasonal_capture,
    seasonal_capture_drain::Drain,
    seasonal_lifecycle, seasonal_manual_capture, seasonal_operator, seasonal_portrait,
    seasonal_reader, seasonal_risk_sql, seasonal_scanner_prep, seasonal_wire,
    tracked_profile_sync::{self, Profile},
    tracked_pve_http::{Source, configured_path},
};
use axum::http::StatusCode;
use rusqlite::{Connection, OpenFlags, OptionalExtension, TransactionBehavior, params};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    env,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::sync::{Semaphore, watch};

const LIMIT: usize = 16;
type BackgroundKey = (String, i64, &'static str);
struct LifecycleSlot<'a> {
    keys: &'a Mutex<HashSet<BackgroundKey>>,
    key: BackgroundKey,
}
impl Drop for LifecycleSlot<'_> {
    fn drop(&mut self) {
        self.keys.lock().unwrap().remove(&self.key);
    }
}

type Flights = HashMap<(String, i64, bool), watch::Receiver<Option<Arc<Upstream>>>>;
pub(crate) struct Service {
    app: Arc<App>,
    reference: Reference,
    players: PathBuf,
    history: PathBuf,
    source: Option<Source>,
    owners: seasonal_risk_sql::OwnerCache,
    reads: Arc<Semaphore>,
    writes: Arc<Semaphore>,
    capture_drain: Drain,
    fetch: Arc<Semaphore>,
    risk: Arc<Semaphore>,
    flights: Mutex<Flights>,
    background: Mutex<HashSet<BackgroundKey>>,
}
enum Upstream {
    Missing,
    Invalid,
    Failed(&'static str),
    Unavailable(&'static str),
    Loaded(Value),
}

// Transport helpers return a bounded set of static error strings. Store only
// these fixed diagnostic categories, never an upstream body, URL or headers.
fn upstream_failure(reason: &str) -> &'static str {
    match reason {
        "public profile request returned an unsuccessful status" => "seasonal_upstream_http_status",
        "public profile request failed" | "range request failed" => "seasonal_upstream_transport",
        "public profile response interrupted" | "interrupted range" | "interrupted profile" => {
            "seasonal_upstream_interrupted"
        }
        "expected partial response" => "seasonal_upstream_range_status",
        "public profile response is too large" | "oversized range" | "oversized profile" => {
            "seasonal_upstream_size"
        }
        "missing entity tag"
        | "weak or changed entity tag"
        | "missing content range"
        | "missing range total"
        | "invalid range total"
        | "invalid or changed source size"
        | "non-contiguous range"
        | "corrupt gzip source"
        | "invalid decoded source size"
        | "multiple content encodings"
        | "unsupported content encoding"
        | "changed content encoding"
        | "missing source encoding"
        | "invalid identity source size"
        | "ambiguous profile response"
        | "invalid source metadata" => "seasonal_upstream_range_integrity",
        _ => "seasonal_upstream_failed",
    }
}
enum Capture {
    Loaded(Value, Value),
    Wrong,
    Missing,
    OutsideSeason,
    Invalid,
    Unavailable,
}
struct AfterCapture {
    inserted: bool,
    nickname: Option<String>,
    read_ok: bool,
}
struct Complete {
    profile: Value,
    capture: Value,
    source: &'static str,
}

fn identity(cycle: &str, aid: i64) -> Value {
    json!({"aid":aid,"mode":"seasonal","cycleId":cycle})
}
fn error(cycle: &str, aid: i64, status: StatusCode, message: &str) -> Reply {
    let mut body = json!({"identity":identity(cycle,aid),"error":message});
    if status == StatusCode::NOT_FOUND && message != "Seasonal profile unavailable" {
        body["code"] = json!("mode_profile_unavailable");
    }
    Reply {
        status,
        data: body,
        public: false,
        source: "upstream",
    }
}
fn version(v: &Value) -> i64 {
    v["profileUpdatedAt"].as_i64().unwrap_or(0)
}
fn scope_config(cycle: &str) -> Option<Config> {
    let conf = Config::from_env();
    conf.ready(cycle, now_ms()).then_some(conf)
}
fn update_lifecycle(
    history: &Path,
    players: &Path,
    cycle: &str,
    aid: i64,
    nickname: &str,
    inserted: bool,
    at: i64,
) -> Result<bool, Box<dyn std::error::Error>> {
    if scope_config(cycle).is_none() {
        return Ok(false);
    }
    let mut db = Connection::open_with_flags(
        history,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    db.busy_timeout(Duration::from_millis(250))?;
    let hours = seasonal_lifecycle::trusted(players, aid).ok().flatten();
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    seasonal_lifecycle::record(&tx, cycle, aid, nickname, hours, inserted, at)?;
    let row = tx
        .query_row(
            "SELECT profile_updated_at,snapshot_count,lifetime_pvp_hours,confirmed_banned
      FROM player_profiles WHERE mode='seasonal' AND cycle_id=?1 AND aid=?2",
            params![cycle, aid],
            |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, Option<f64>>(2)?,
                    r.get::<_, bool>(3)?,
                ))
            },
        )
        .optional()?;
    if let Some((prev, count, hours, false)) = row {
        if hours.is_none() {
            seasonal_scanner_prep::enqueue(&tx, cycle, aid, "linked_pvp", 3, None, at)?;
        } else if count == 1 {
            seasonal_scanner_prep::enqueue(&tx, cycle, aid, "profile", 3, Some(prev), at)?;
        }
    }
    tx.commit()?;
    Ok(true)
}
impl Service {
    pub(crate) fn new(app: Arc<App>, reference: Reference, capture_drain: Drain) -> Arc<Self> {
        Arc::new(Self {
            app,
            reference,
            players: configured_path(&["SQLITE_PATH"], "/data/players.db"),
            history: configured_path(
                &["PROGRESSION_SQLITE_PATH", "PROGRESSION_DB_PATH"],
                "/data/progression.db",
            ),
            source: Source::connect(),
            owners: Default::default(),
            reads: Arc::new(Semaphore::new(8)),
            writes: Arc::new(Semaphore::new(2)),
            capture_drain,
            fetch: Arc::new(Semaphore::new(4)),
            risk: Arc::new(Semaphore::new(1)),
            flights: Mutex::default(),
            background: Mutex::default(),
        })
    }

    async fn stored(&self, cycle: &str, aid: i64) -> Result<Option<Value>, ()> {
        let Ok(Ok(permit)) = tokio::time::timeout(
            Duration::from_millis(250),
            self.reads.clone().acquire_owned(),
        )
        .await
        else {
            return Err(());
        };
        let path = self.history.clone();
        let cycle = cycle.to_owned();
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            seasonal_reader::job(&path, &cycle, aid)
                .map(|v| (!v.is_null()).then_some(v))
                .map_err(|_| ())
        })
        .await
        .map_err(|_| ())?
    }

    async fn load(&self, aid: i64, force: bool) -> Upstream {
        let Some((source, url)) = self.source.as_ref().zip(
            env::var("SEASONAL_PROFILE_URL_TEMPLATE")
                .ok()
                .and_then(|template| seasonal_operator::endpoint(&template, aid)),
        ) else {
            return Upstream::Unavailable("seasonal_upstream_unconfigured");
        };
        let Ok(Ok(_permit)) =
            tokio::time::timeout(Duration::from_secs(2), self.fetch.clone().acquire_owned()).await
        else {
            return Upstream::Unavailable("seasonal_upstream_admission");
        };
        let url = source.seasonal_profile_url(url);
        // A multipart request must not keep a shared web fetch permit indefinitely.
        let Ok(upstream) = tokio::time::timeout(Duration::from_secs(8), async {
            // A cold UNTAR read has no usable snapshot. Request a fresh version
            // just like a manual refresh, without changing archive/cache hits.
            if force || crate::night_ranges::untar(&url) {
                tracked_profile_sync::fetch(&source.client, &url).await
            } else {
                tracked_profile_sync::fetch_cached(&source.client, &url).await
            }
        })
        .await
        else {
            return Upstream::Failed("seasonal_upstream_timeout");
        };
        match upstream {
            Ok(Profile::Missing) => Upstream::Missing,
            Ok(Profile::Found(doc)) => serde_json::from_str(doc.get())
                .map(Upstream::Loaded)
                .unwrap_or(Upstream::Invalid),
            Err("public profile returned invalid JSON") => Upstream::Invalid,
            Err(reason) => Upstream::Failed(upstream_failure(reason)),
        }
    }

    async fn upstream(self: &Arc<Self>, cycle: &str, aid: i64, force: bool) -> Arc<Upstream> {
        let key = (cycle.to_owned(), aid, force);
        let mut pending = {
            let mut active = self.flights.lock().unwrap();
            if let Some(job) = active.get(&key) {
                job.clone()
            } else {
                if active.len() >= LIMIT {
                    return Arc::new(Upstream::Unavailable("seasonal_upstream_admission"));
                }
                let (send, recv) = watch::channel(None);
                active.insert(key.clone(), recv.clone());
                let state = self.clone();
                tokio::spawn(async move {
                    let reply = state.load(aid, force).await;
                    let _ = send.send(Some(Arc::new(reply)));
                    state.flights.lock().unwrap().remove(&key);
                });
                recv
            }
        };
        loop {
            if let Some(value) = pending.borrow().clone() {
                return value;
            }
            if pending.changed().await.is_err() {
                return Arc::new(Upstream::Unavailable("seasonal_upstream_flight_closed"));
            }
        }
    }

    fn task<F, Fut>(self: &Arc<Self>, cycle: &str, aid: i64, kind: &'static str, run: F)
    where
        F: FnOnce(Arc<Self>, String) -> Fut + Send + 'static,
        Fut: std::future::Future<Output = ()> + Send + 'static,
    {
        let key = (cycle.to_owned(), aid, kind);
        {
            let mut active = self.background.lock().unwrap();
            if active.len() >= LIMIT || !active.insert(key.clone()) {
                return;
            }
        }
        let state = self.clone();
        tokio::spawn(async move {
            run(state.clone(), key.0.clone()).await;
            state.background.lock().unwrap().remove(&key);
        });
    }

    fn reserve_lifecycle(
        &self,
        cycle: &str,
        aid: i64,
        after: Option<&AfterCapture>,
    ) -> Option<LifecycleSlot<'_>> {
        after?.nickname.as_ref()?;
        let key = (cycle.to_owned(), aid, "lifecycle");
        let mut active = self.background.lock().unwrap();
        if active.len() >= LIMIT || !active.insert(key.clone()) {
            return None;
        }
        Some(LifecycleSlot {
            keys: &self.background,
            key,
        })
    }

    fn complete_capture(
        &self,
        cycle: &str,
        aid: i64,
        after: Option<AfterCapture>,
        slot: Option<LifecycleSlot<'_>>,
        at: i64,
    ) -> bool {
        let Some(after) = after else {
            return true;
        };
        // A committed history change must mark the average even if a following
        // read failed or found a newer version. Do not publish stale lifecycle
        // data when that read does not justify it.
        let dirty = !after.inserted
            || tracked_profile_sync::mark_average_dirty(&format!("seasonal:{cycle}"), at);
        let Some(nickname) = after.nickname else {
            return dirty && after.read_ok && !after.inserted;
        };
        let Some(_slot) = slot else {
            // Existing duplicate/limit behavior is not a repair guarantee.
            return dirty && !after.inserted;
        };
        let applied = update_lifecycle(
            &self.history,
            &self.players,
            cycle,
            aid,
            &nickname,
            after.inserted,
            at,
        )
        .unwrap_or(false);
        dirty && applied
    }

    fn schedule_risk(self: &Arc<Self>, cycle: &str, aid: i64) {
        self.task(cycle, aid, "risk", move |state, cycle| async move {
            tokio::time::sleep(Duration::from_secs(1)).await;
            let Ok(Ok(permit)) =
                tokio::time::timeout(Duration::from_secs(2), state.risk.clone().acquire_owned())
                    .await
            else {
                return;
            };
            let _ = tokio::task::spawn_blocking(move || {
                let _permit = permit;
                let _ = seasonal_risk_sql::evaluate(&state.owners, &cycle, aid, now_ms(), true);
            })
            .await;
        });
    }

    async fn capture(
        self: &Arc<Self>,
        cycle: &str,
        aid: i64,
        upstream: Arc<Upstream>,
        at: i64,
    ) -> Capture {
        let Ok(Ok(permit)) =
            tokio::time::timeout(Duration::from_secs(2), self.writes.clone().acquire_owned()).await
        else {
            return Capture::Unavailable;
        };
        let state = self.clone();
        let cycle = cycle.to_owned();
        let Some(reply) = self.capture_drain.spawn(move |send| {
            let _permit = permit;
            let (result, after) = state.capture_blocking(&cycle, aid, upstream.as_ref(), at);
            let slot = state.reserve_lifecycle(&cycle, aid, after.as_ref());
            let _ = send.send(result);
            state.complete_capture(&cycle, aid, after, slot, at)
        }) else {
            return Capture::Unavailable;
        };
        reply.await.unwrap_or(Capture::Unavailable)
    }

    fn capture_blocking(
        &self,
        cycle: &str,
        aid: i64,
        upstream: &Upstream,
        at: i64,
    ) -> (Capture, Option<AfterCapture>) {
        let Some(options) =
            scope_config(cycle).and_then(|conf| seasonal_manual_capture::options(cycle, &conf))
        else {
            return (Capture::Unavailable, None);
        };
        let Upstream::Loaded(document) = upstream else {
            return (Capture::Unavailable, None);
        };
        let mut parsed = match seasonal_wire::parse_for_account(document, &options, aid) {
            Ok(data) => data["profile"].clone(),
            Err(("account_mismatch", _)) => return (Capture::Wrong, None),
            Err(("outside_season", _)) => return (Capture::OutsideSeason, None),
            Err(("no_completed_raids", _)) => return (Capture::Missing, None),
            Err(_) => return (Capture::Invalid, None),
        };
        let stored =
            seasonal_capture::store(&self.history, document, &options, aid, 1, at, None).ok();
        let Some(record) = stored.filter(|v| v["ok"] == true) else {
            return (Capture::Unavailable, None);
        };
        let mut after = AfterCapture {
            inserted: record["capture"]["inserted"] == true,
            nickname: None,
            read_ok: false,
        };
        let Ok(saved) = seasonal_reader::job(&self.history, cycle, aid) else {
            return (Capture::Unavailable, Some(after));
        };
        if saved.is_null() {
            return (Capture::Unavailable, Some(after));
        }
        after.read_ok = true;
        if version(&saved) > version(&parsed) && saved["confirmedBanned"] != true {
            return (
                Capture::Loaded(saved, json!({"inserted":false,"status":"stored"})),
                Some(after),
            );
        }
        after.nickname = parsed["nickname"].as_str().map(str::to_owned);
        if version(&saved) == version(&parsed) {
            for field in [
                "selectedSeasonalPerkIds",
                "personalSeasonalPerkIds",
                "seasonalPerkDefinitions",
            ] {
                if parsed.get(field).is_none()
                    && let Some(value) = saved.get(field)
                {
                    parsed[field] = value.clone();
                }
            }
        }
        parsed["lifetimePvpHours"] = saved["lifetimePvpHours"].clone();
        parsed["pvpEnrichment"] = saved["pvpEnrichment"].clone();
        (
            Capture::Loaded(parsed, record["capture"].clone()),
            Some(after),
        )
    }

    async fn saved(
        self: &Arc<Self>,
        cycle: &str,
        aid: i64,
        profile: Value,
        force: bool,
        allow_stale: bool,
    ) -> Reply {
        let capture = if profile["snapshotCount"].as_i64() == Some(0) {
            let state = self.clone();
            let active = cycle.to_owned();
            let nickname = profile["nickname"].as_str().map(str::to_owned);
            let at = now_ms();
            match tokio::time::timeout(
                Duration::from_millis(250),
                self.writes.clone().acquire_owned(),
            )
            .await
            {
                Ok(Ok(permit)) => {
                    match self.capture_drain.spawn(move |send| {
                        let _permit = permit;
                        let capture = scope_config(&active).and_then(|_| {
                            seasonal_capture::repair_initial(&state.history, &active, aid, at)
                                .ok()
                                .flatten()
                        });
                        let after = capture.as_ref().map(|record| AfterCapture {
                            inserted: record["inserted"] == true,
                            nickname,
                            read_ok: true,
                        });
                        let slot = state.reserve_lifecycle(&active, aid, after.as_ref());
                        let _ = send.send(capture);
                        state.complete_capture(&active, aid, after, slot, at)
                    }) {
                        Some(reply) => reply.await.ok().flatten(),
                        None => None,
                    }
                }
                _ => None,
            }
        } else {
            None
        };
        let capture = capture.unwrap_or_else(|| json!({"inserted":false,"status":"stored"}));
        self.render(
            cycle,
            aid,
            Complete {
                profile,
                capture,
                source: "stored",
            },
            force,
            allow_stale,
        )
        .await
    }

    pub(crate) async fn profile(
        self: &Arc<Self>,
        cycle: &str,
        aid: i64,
        force: bool,
        allow_stale: bool,
        phases: &mut Phases,
    ) -> Reply {
        if self.app.config.archive_end(cycle, now_ms()).is_some() {
            phases.seasonal_cycle = Some(cycle.to_owned());
            let Ok(saved) = self.stored(cycle, aid).await else {
                phases.seasonal_failure = Some(("storage", "seasonal_storage_read"));
                return error(
                    cycle,
                    aid,
                    StatusCode::SERVICE_UNAVAILABLE,
                    "Seasonal profile storage unavailable",
                );
            };
            let Some(profile) = saved else {
                phases.seasonal_failure = Some(("storage", "seasonal_archive_missing"));
                let mut reply = error(
                    cycle,
                    aid,
                    StatusCode::NOT_FOUND,
                    "Seasonal profile not found",
                );
                reply.data["archived"] = json!(true);
                return reply;
            };
            let capture = json!({"inserted":false,"status":"stored"});
            return self
                .render(
                    cycle,
                    aid,
                    Complete {
                        profile,
                        capture,
                        source: "stored",
                    },
                    false,
                    true,
                )
                .await;
        }
        if scope_config(cycle).is_none() {
            return error(
                cycle,
                aid,
                StatusCode::NOT_FOUND,
                "Seasonal profile unavailable",
            );
        }
        phases.seasonal_cycle = Some(cycle.to_owned());
        let started = Instant::now();
        let mut saved = self.stored(cycle, aid).await.ok().flatten();
        phases.store = Some(started.elapsed().as_millis() as u64);
        if let Some(saved) = saved
            .as_ref()
            .filter(|p| !force && p["pvpStatsParserVersion"].as_i64().unwrap_or(0) >= 1)
        {
            return self
                .saved(cycle, aid, saved.clone(), force, allow_stale)
                .await;
        }
        let started = Instant::now();
        let upstream = self.upstream(cycle, aid, force).await;
        phases.profile = Some(started.elapsed().as_millis() as u64);
        let (failure, message, reason) = match upstream.as_ref() {
            Upstream::Loaded(_) => {
                let at = now_ms();
                match self.capture(cycle, aid, upstream, at).await {
                    Capture::Loaded(profile, capture) => {
                        let source = if capture["status"] == "stored" {
                            "stored"
                        } else {
                            "upstream"
                        };
                        return self
                            .render(
                                cycle,
                                aid,
                                Complete {
                                    profile,
                                    capture,
                                    source,
                                },
                                force,
                                allow_stale,
                            )
                            .await;
                    }
                    Capture::Wrong => {
                        phases.seasonal_failure = Some(("upstream", "seasonal_account_mismatch"));
                        return error(
                            cycle,
                            aid,
                            StatusCode::BAD_GATEWAY,
                            "Seasonal profile account mismatch",
                        );
                    }
                    Capture::Missing => (
                        StatusCode::NOT_FOUND,
                        "Seasonal profile not found",
                        "seasonal_no_completed_raids",
                    ),
                    Capture::OutsideSeason => (
                        StatusCode::NOT_FOUND,
                        "Seasonal profile not found",
                        "seasonal_outside_season",
                    ),
                    Capture::Invalid => (
                        StatusCode::BAD_GATEWAY,
                        "Invalid Seasonal profile payload",
                        "seasonal_invalid_payload",
                    ),
                    Capture::Unavailable => {
                        phases.seasonal_failure = Some(("storage", "seasonal_storage_capture"));
                        return error(
                            cycle,
                            aid,
                            StatusCode::SERVICE_UNAVAILABLE,
                            "Seasonal profile storage unavailable",
                        );
                    }
                }
            }
            Upstream::Missing => (
                StatusCode::NOT_FOUND,
                "Seasonal profile not found",
                "seasonal_upstream_missing",
            ),
            Upstream::Invalid => (
                StatusCode::BAD_GATEWAY,
                "Invalid Seasonal profile payload",
                "seasonal_invalid_json",
            ),
            Upstream::Failed(reason) => (
                StatusCode::BAD_GATEWAY,
                "Failed to fetch Seasonal profile",
                *reason,
            ),
            Upstream::Unavailable(reason) => (
                StatusCode::SERVICE_UNAVAILABLE,
                "Seasonal upstream endpoint is not configured",
                *reason,
            ),
        };
        phases.seasonal_failure = Some(("upstream", reason));
        if failure == StatusCode::NOT_FOUND && saved.is_none() {
            // A failed read is not proof of absence. Also recheck for a
            // concurrent capture of this same cycle while we fetched.
            match self.stored(cycle, aid).await {
                Ok(snapshot) => saved = snapshot,
                Err(()) => {
                    phases.seasonal_failure = Some(("storage", "seasonal_storage_read"));
                    return error(
                        cycle,
                        aid,
                        StatusCode::SERVICE_UNAVAILABLE,
                        "Seasonal profile storage unavailable",
                    );
                }
            }
        }
        if let Some(saved) = saved {
            let mut reply = self.saved(cycle, aid, saved, force, allow_stale).await;
            // Keep the last good profile visible without reporting a successful refresh.
            if force && reply.status == StatusCode::OK {
                reply.data["refreshFailed"] = json!(true);
            }
            reply
        } else {
            error(cycle, aid, failure, message)
        }
    }

    async fn render(
        self: &Arc<Self>,
        cycle: &str,
        aid: i64,
        complete: Complete,
        force: bool,
        allow_stale: bool,
    ) -> Reply {
        let Complete {
            profile,
            capture,
            source,
        } = complete;
        let (risk, fresh) = match tokio::time::timeout(
            Duration::from_millis(250),
            self.reads.clone().acquire_owned(),
        )
        .await
        {
            Ok(Ok(permit)) => {
                let cycle = cycle.to_owned();
                let updated = version(&profile);
                tokio::task::spawn_blocking(move || {
                    let _permit = permit;
                    player_risk::read_seasonal_profile(aid, &cycle, updated, allow_stale)
                        .unwrap_or_default()
                })
                .await
                .unwrap_or_default()
            }
            _ => (Value::Null, false),
        };
        if !fresh && self.app.config.archive_end(cycle, now_ms()).is_none() {
            self.schedule_risk(cycle, aid);
        }
        let mut view = seasonal_portrait::project(&profile);
        view["viewModel"]["risk"] = risk.clone();
        profile_enrichment::seasonal(
            &self.app.storage,
            &self.reference,
            cycle,
            &mut view["viewModel"],
        )
        .await;
        Reply::success(
            json!({"profile":profile,"capture":capture,"identity":identity(cycle,aid),"archived":self.app.config.archive_end(cycle,now_ms()).is_some(),
            "risk":risk,"comparisonStats":view["comparisonStats"],"viewModel":view["viewModel"]}),
            !force,
            source,
        )
    }
}
