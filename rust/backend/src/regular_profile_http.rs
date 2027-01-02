//! Native Regular branch of /api/player/profile.
use crate::{
    arena_profile_http::{Phases, Reply},
    compute::Worker,
    http::App,
    now_ms,
    persistent_profile_view::{self, Portrait, ProfileSource},
    player_risk, profile_enrichment, pve_risk_sql,
    reference::Reference,
    regular_risk_sql,
    seasonal_capture_drain::{Drain, Ticket},
    snapshot_normalization::Mode,
    snapshot_upstream, tarkov_profile_parser, tarkov_xp_reference,
    tracked_profile_sync::{self, Job, Profile},
    tracked_pve_http::{Source, configured_path},
};
use axum::http::StatusCode;
use serde_json::{Value, json, value::RawValue};
use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::sync::{Semaphore, watch};

const CYCLE: &str = "persistent";
const REFRESH_MS: i64 = 5 * 60_000;
const LIMIT: usize = 16;
type Flights = HashMap<(&'static str, i64, bool), watch::Receiver<Option<Arc<Upstream>>>>;
type ScheduleKey = (i64, &'static str, i64);

enum CaptureAdmission {
    Queued,
    AtCapacity,
    Closing,
}

fn refresh_failed(mut stored: Reply) -> Reply {
    stored.data["capture"]["status"] = json!("refresh_failed");
    stored
}

struct CaptureSlot {
    service: Arc<Service>,
    key: ScheduleKey,
}

impl Drop for CaptureSlot {
    fn drop(&mut self) {
        self.service.scheduling.lock().unwrap().remove(&self.key);
    }
}

pub(crate) struct Service {
    app: Arc<App>,
    worker: Worker,
    references: Reference,
    players: PathBuf,
    history: PathBuf,
    source: Option<Source>,
    fetch: Arc<Semaphore>,
    reads: Arc<Semaphore>,
    writes: Arc<Semaphore>,
    risk: Arc<Semaphore>,
    risk_read: Arc<Semaphore>,
    flights: Mutex<Flights>,
    scheduling: Mutex<HashSet<ScheduleKey>>,
    capture_drain: Drain,
}
struct Fetched {
    source: Box<RawValue>,
    parsed: Value,
    aids: Vec<String>,
    version: i64,
}
enum Upstream {
    Missing,
    Unavailable,
    Loaded(Fetched),
}
impl Service {
    pub(crate) fn new(
        app: Arc<App>,
        worker: Worker,
        references: Reference,
        capture_drain: Drain,
    ) -> Arc<Self> {
        Arc::new(Self {
            app,
            worker,
            references,
            players: configured_path(&["SQLITE_PATH"], "/data/players.db"),
            history: configured_path(
                &["PROGRESSION_SQLITE_PATH", "PROGRESSION_DB_PATH"],
                "/data/progression.db",
            ),
            source: Source::connect(),
            fetch: Arc::new(Semaphore::new(4)),
            reads: Arc::new(Semaphore::new(8)),
            writes: Arc::new(Semaphore::new(2)),
            risk: Arc::new(Semaphore::new(2)),
            risk_read: Arc::new(Semaphore::new(8)),
            flights: Mutex::default(),
            scheduling: Mutex::default(),
            capture_drain,
        })
    }

    async fn stored(&self, aid: i64, phases: &mut Phases) -> Result<Option<Value>, &'static str> {
        let computed = self
            .worker
            .compute_scheduled(
                json!({"kind":"stored_pvp_snapshot_v2","args":[aid]}),
                crate::compute::QueueClass::Interactive,
            )
            .await
            .map_err(|error| error.reason)?;
        phases.store_queue = Some(computed.queue_ms);
        phases.store_worker = Some(computed.worker_ms);
        let result = computed.value;
        if result.is_null() {
            return Ok(None);
        }
        (result["aid"].as_i64() == Some(aid)
            && result["mode"] == "regular"
            && result["stats"]["nickname"].is_string())
        .then_some(Some(result))
        .ok_or("protocol")
    }

    async fn load(&self, mode: Mode, aid: i64, force: bool) -> Upstream {
        let Some(source) = &self.source else {
            return Upstream::Unavailable;
        };
        let Ok(Ok(_permit)) =
            tokio::time::timeout(Duration::from_secs(2), self.fetch.clone().acquire_owned()).await
        else {
            return Upstream::Unavailable;
        };
        let url = source.url_mode(mode, aid);
        let upstream = if force {
            tracked_profile_sync::fetch(&source.client, &url).await
        } else {
            self.app
                .profile_reads
                .fetch(mode, &source.client, url)
                .await
        };
        match upstream {
            Ok(Profile::Missing) => Upstream::Missing,
            Ok(Profile::Found(source)) => tokio::task::spawn_blocking(move || {
                let Some(raw) = serde_json::from_str::<Value>(source.get())
                    .ok()
                    .filter(|raw| {
                        raw["aid"].as_f64() == Some(aid as f64) && raw["info"].is_object()
                    })
                else {
                    return Upstream::Unavailable;
                };
                let Ok(parsed) =
                    tarkov_profile_parser::parse(&raw, tarkov_xp_reference::fallback())
                else {
                    return Upstream::Unavailable;
                };
                let Ok(aids) = snapshot_upstream::achievement_ids(source.get().as_bytes()) else {
                    return Upstream::Unavailable;
                };
                let version =
                    tarkov_profile_parser::profile_updated_at(&raw["updated"]).unwrap_or(0);
                Upstream::Loaded(Fetched {
                    source,
                    parsed,
                    aids,
                    version,
                })
            })
            .await
            .unwrap_or(Upstream::Unavailable),
            Err(_) => Upstream::Unavailable,
        }
    }

    async fn upstream(self: &Arc<Self>, mode: Mode, aid: i64, force: bool) -> Arc<Upstream> {
        let key = (mode.as_str(), aid, force);
        let mut pending = {
            let mut flights = self.flights.lock().unwrap();
            if let Some(existing) = flights.get(&key) {
                existing.clone()
            } else {
                if flights.len() >= LIMIT {
                    return Arc::new(Upstream::Unavailable);
                }
                let (send, recv) = watch::channel(None);
                flights.insert(key, recv.clone());
                let state = self.clone();
                tokio::spawn(async move {
                    let reply = state.load(mode, aid, force).await;
                    let _ = send.send(Some(Arc::new(reply)));
                    state.flights.lock().unwrap().remove(&key);
                });
                recv
            }
        };
        loop {
            if let Some(reply) = pending.borrow().clone() {
                return reply;
            }
            if pending.changed().await.is_err() {
                return Arc::new(Upstream::Unavailable);
            }
        }
    }

    fn background<F, Fut>(self: &Arc<Self>, aid: i64, kind: &'static str, version: i64, run: F)
    where
        F: FnOnce(Arc<Self>) -> Fut + Send + 'static,
        Fut: std::future::Future<Output = ()> + Send + 'static,
    {
        {
            let mut active = self.scheduling.lock().unwrap();
            if active.len() >= LIMIT || !active.insert((aid, kind, version)) {
                return;
            }
        }
        let state = self.clone();
        tokio::spawn(async move {
            run(state.clone()).await;
            state
                .scheduling
                .lock()
                .unwrap()
                .remove(&(aid, kind, version));
        });
    }

    fn schedule_capture(
        self: &Arc<Self>,
        mode: Mode,
        aid: i64,
        kind: &'static str,
        version: i64,
        upstream: Option<Arc<Upstream>>,
    ) -> CaptureAdmission {
        // A duplicate accepted before close can share existing work. A
        // duplicate presented after close must not be reported as new work.
        let Some(ticket) = self.capture_drain.admit() else {
            return CaptureAdmission::Closing;
        };
        let key = (aid, kind, version);
        {
            let mut active = self.scheduling.lock().unwrap();
            if active.contains(&key) {
                ticket.complete(true);
                return CaptureAdmission::Queued;
            }
            if active.len() >= LIMIT {
                ticket.complete(true);
                return CaptureAdmission::AtCapacity;
            }
            active.insert(key);
        }
        let slot = CaptureSlot {
            service: self.clone(),
            key,
        };
        let state = self.clone();
        tokio::spawn(async move {
            let upstream = match upstream {
                Some(upstream) => upstream,
                None => state.upstream(mode, aid, true).await,
            };
            if let Upstream::Loaded(snapshot) = upstream.as_ref() {
                state.capture(mode, aid, snapshot, slot, ticket).await;
            } else {
                // No database mutation was started.
                drop(slot);
                ticket.complete(true);
            }
        });
        CaptureAdmission::Queued
    }

    async fn capture(
        self: &Arc<Self>,
        mode: Mode,
        aid: i64,
        snapshot: &Fetched,
        slot: CaptureSlot,
        ticket: Ticket,
    ) {
        if snapshot.version <= 0 {
            drop(slot);
            ticket.complete(true);
            return;
        }
        let Ok(Ok(permit)) =
            tokio::time::timeout(Duration::from_secs(2), self.writes.clone().acquire_owned()).await
        else {
            // Already admitted, but never received a permit to write.
            drop(slot);
            ticket.complete(false);
            return;
        };
        let raw = snapshot.source.clone();
        let job = Job {
            progression: self.history.clone(),
            players: self.players.clone(),
            mode,
            aid,
            expected: snapshot.version,
        };
        let persisted = tokio::task::spawn_blocking(move || {
            let result = tracked_profile_sync::capture_for_web(&job, &raw);
            let persisted = result.is_ok();
            drop(permit);
            drop(slot);
            ticket.complete(result.unwrap_or(false));
            persisted
        })
        .await
        .unwrap_or(false);
        if persisted {
            self.schedule_mode_risk(mode, aid);
        }
    }

    fn schedule_mode_risk(self: &Arc<Self>, mode: Mode, aid: i64) {
        let kind = match mode {
            Mode::Regular => "risk",
            Mode::Pve => "pve-risk",
        };
        self.background(aid, kind, 0, move |state| async move {
            let Ok(Ok(_permit)) =
                tokio::time::timeout(Duration::from_secs(2), state.risk.clone().acquire_owned())
                    .await
            else {
                return;
            };
            match mode {
                Mode::Regular => {
                    let _ =
                        regular_risk_sql::refresh_with_worker(&state.worker, aid, now_ms(), true)
                            .await;
                }
                Mode::Pve => {
                    let players = state.players.clone();
                    let admin = configured_path(
                        &["ADMIN_ANALYTICS_SQLITE_PATH"],
                        "/data/admin-analytics.db",
                    );
                    let _ = tokio::task::spawn_blocking(move || {
                        pve_risk_sql::evaluate(&players, &admin, aid, now_ms(), true)
                    })
                    .await;
                }
            }
        });
    }

    fn schedule_refresh(self: &Arc<Self>, mode: Mode, aid: i64) {
        let kind = match mode {
            Mode::Regular => "refresh",
            Mode::Pve => "pve-refresh",
        };
        self.schedule_capture(mode, aid, kind, 0, None);
    }

    pub(crate) async fn profile(
        self: &Arc<Self>,
        aid: i64,
        force: bool,
        wait: bool,
        phases: &mut Phases,
    ) -> Reply {
        let identity = json!({"aid":aid,"mode":"regular","cycleId":CYCLE});
        let storage_started = Instant::now();
        let stored = self.stored(aid, phases).await;
        phases.store = Some(storage_started.elapsed().as_millis() as u64);
        let saved = match stored {
            Ok(saved) => saved,
            Err(reason) => {
                phases.failure = Some(match reason {
                    "queue_full" => ("compute", "regular_snapshot_queue_full"),
                    "deadline" => ("compute", "regular_snapshot_deadline"),
                    "protocol" => ("compute", "regular_snapshot_protocol"),
                    _ => ("storage", "regular_snapshot_unavailable"),
                });
                return Reply {
                    status: StatusCode::SERVICE_UNAVAILABLE,
                    data: json!({"error":"Stored profile unavailable","identity":identity}),
                    public: false,
                    source: "stored",
                };
            }
        };
        if let Some(saved) = saved.as_ref().filter(|_| !(force && wait)) {
            let stale_parser = saved["stats"]["pvpStatsParserVersion"]
                .as_i64()
                .unwrap_or(0)
                < tarkov_profile_parser::PARSER as i64;
            let stale_storage =
                now_ms().saturating_sub(saved["capturedAt"].as_i64().unwrap_or(0)) >= REFRESH_MS;
            if force || stale_parser || stale_storage {
                self.schedule_refresh(Mode::Regular, aid);
            }
            return self.saved_reply(aid, saved, force, phases).await;
        }
        let source_started = Instant::now();
        let upstream = self.upstream(Mode::Regular, aid, force).await;
        phases.profile = Some(source_started.elapsed().as_millis() as u64);
        match upstream.as_ref() {
            Upstream::Loaded(current) => {
                if let Some(old) = saved.as_ref().filter(|saved| {
                    saved["upstreamUpdatedAt"].as_i64().unwrap_or(0) > current.version
                }) {
                    return self.saved_reply(aid, old, force, phases).await;
                }
                let Ok(profile) = ProfileSource::from_wire(&current.source, &current.aids) else {
                    return Reply {
                        status: StatusCode::BAD_GATEWAY,
                        data: json!({"error":"Failed to fetch player profile","identity":identity}),
                        public: false,
                        source: "upstream",
                    };
                };
                let stats = current.parsed["stats"].clone();
                let updated_at = profile.updated().filter(|n| *n != 0.0);
                let (body, original) = self
                    .render(
                        aid,
                        &stats,
                        profile,
                        current.aids.clone(),
                        Value::Null,
                        phases,
                    )
                    .await;
                if matches!(
                    self.schedule_capture(
                        Mode::Regular,
                        aid,
                        "capture",
                        current.version,
                        Some(upstream.clone())
                    ),
                    CaptureAdmission::Closing | CaptureAdmission::AtCapacity
                ) {
                    if let Some(old) = saved.as_ref() {
                        return refresh_failed(self.saved_reply(aid, old, force, phases).await);
                    }
                    return Reply {
                        status: StatusCode::SERVICE_UNAVAILABLE,
                        data: json!({"error":"Profile capture temporarily unavailable","identity":identity}),
                        public: false,
                        source: "upstream",
                    };
                }
                Reply::success(
                    json!({"profile":original,"stats":stats,"achievementIds":current.aids,
                    "profileUpdatedAt":updated_at,"identity":identity,"risk":body["viewModel"]["risk"],
                    "comparisonStats":body["comparisonStats"],"viewModel":body["viewModel"]}),
                    !force,
                    "upstream",
                )
            }
            Upstream::Missing | Upstream::Unavailable if saved.is_some() => refresh_failed(
                self.saved_reply(aid, saved.as_ref().unwrap(), force, phases)
                    .await,
            ),
            Upstream::Missing => Reply {
                status: StatusCode::NOT_FOUND,
                data: json!({"error":"Profile not found. It may be private, or hasn't been viewed on tarkov.dev yet — open it there once to cache it, then retry.","identity":identity}),
                public: false,
                source: "upstream",
            },
            _ => Reply {
                status: StatusCode::BAD_GATEWAY,
                data: json!({"error":"Failed to fetch player profile","identity":identity}),
                public: false,
                source: "upstream",
            },
        }
    }

    async fn render(
        &self,
        aid: i64,
        stats: &Value,
        profile: ProfileSource,
        achievement_ids: Vec<String>,
        captured_at: Value,
        phases: &mut Phases,
    ) -> (Value, Value) {
        let updated = stats["profileUpdatedAt"].as_i64().unwrap_or(0);
        let parser = stats["pvpStatsParserVersion"].as_i64().unwrap_or(0);
        let risk_started = Instant::now();
        let risk = match tokio::time::timeout(
            Duration::from_millis(250),
            self.risk_read.clone().acquire_owned(),
        )
        .await
        {
            Ok(Ok(permit)) => tokio::task::spawn_blocking(move || {
                let _permit = permit;
                player_risk::read_regular_profile(aid, updated, parser).unwrap_or_default()
            })
            .await
            .unwrap_or_default(),
            _ => Value::Null,
        };
        phases.risk = Some(
            phases
                .risk
                .unwrap_or(0)
                .saturating_add(risk_started.elapsed().as_millis() as u64),
        );
        let (mut result, original) = persistent_profile_view::project_and_source(Portrait {
            aid,
            mode: "regular",
            cycle_id: CYCLE,
            profile,
            stats: stats.clone(),
            achievement_ids,
            captured_at,
            risk,
        });
        let enrichment_started = Instant::now();
        let enrichment = profile_enrichment::persistent(
            &self.app.storage,
            Some(&self.references),
            "regular",
            &mut result["viewModel"],
        )
        .await;
        for (total, current) in [
            (&mut phases.baseline, enrichment.baseline),
            (&mut phases.metadata, enrichment.metadata),
            (&mut phases.mastery, enrichment.mastery),
        ] {
            if let Some(ms) = current {
                *total = Some(total.unwrap_or(0).saturating_add(ms));
            }
        }
        // Includes baseline/reference/mastery lookups and decoration, not the
        // upstream request or worker. Sum when a failed refresh renders twice.
        phases.enrichment = Some(
            phases
                .enrichment
                .unwrap_or(0)
                .saturating_add(enrichment_started.elapsed().as_millis() as u64),
        );
        (result, original)
    }

    async fn saved_reply(
        self: &Arc<Self>,
        aid: i64,
        saved: &Value,
        force: bool,
        phases: &mut Phases,
    ) -> Reply {
        let stats = &saved["stats"];
        let ids = serde_json::from_value(saved["achievementIds"].clone()).unwrap_or_default();
        let (body, _) = self
            .render(
                aid,
                stats,
                ProfileSource::default(),
                ids,
                saved["capturedAt"].clone(),
                phases,
            )
            .await;
        if body["viewModel"]["risk"].is_null() {
            self.schedule_mode_risk(Mode::Regular, aid);
        }
        let updated = tarkov_profile_parser::number(&stats["profileUpdatedAt"])
            .filter(|n| *n != 0.0)
            .or_else(|| saved["upstreamUpdatedAt"].as_f64());
        Reply::success(
            json!({"profile":null,"stats":stats,"achievementIds":saved["achievementIds"],
            "profileUpdatedAt":updated,"identity":{"aid":aid,"mode":"regular","cycleId":CYCLE},
            "risk":body["viewModel"]["risk"],"comparisonStats":body["comparisonStats"],
            "capture":{"inserted":false,"status":"stored"},"freshness":body["viewModel"]["freshness"],
            "viewModel":body["viewModel"]}),
            !force,
            "stored",
        )
    }
}

struct PvePortrait<'a> {
    stats: &'a Value,
    ids: Vec<String>,
    captured_at: Value,
    source: ProfileSource,
    capture: &'static str,
}

impl Service {
    async fn stored_pve(&self, aid: i64) -> Result<Option<pve_risk_sql::StoredPve>, ()> {
        let Ok(Ok(permit)) = tokio::time::timeout(
            Duration::from_millis(250),
            self.reads.clone().acquire_owned(),
        )
        .await
        else {
            return Err(());
        };
        let players = self.players.clone();
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            pve_risk_sql::load(&players, aid).map_err(|_| ())
        })
        .await
        .map_err(|_| ())?
    }

    pub(crate) async fn pve_profile(
        self: &Arc<Self>,
        aid: i64,
        force: bool,
        wait: bool,
        allow_stale: bool,
        phases: &mut Phases,
    ) -> Reply {
        let unavailable = || Reply {
            status: StatusCode::SERVICE_UNAVAILABLE,
            data: json!({"error":"Failed to load player profile"}),
            public: false,
            source: "upstream",
        };
        let started = Instant::now();
        let stored = self.stored_pve(aid).await;
        phases.store = Some(started.elapsed().as_millis() as u64);
        let Ok(saved) = stored else {
            phases.failure = Some(("storage", "pve_storage_read"));
            return unavailable();
        };
        if let Some(saved) = saved.as_ref().filter(|_| !(force && wait)) {
            if force
                || saved.stats["pvpStatsParserVersion"].as_i64().unwrap_or(0)
                    < tarkov_profile_parser::PARSER as i64
            {
                self.schedule_refresh(Mode::Pve, aid);
            }
            return self.saved_pve(aid, saved, force, allow_stale).await;
        }
        let started = Instant::now();
        let upstream = self.upstream(Mode::Pve, aid, force).await;
        phases.profile = Some(started.elapsed().as_millis() as u64);
        match upstream.as_ref() {
            Upstream::Loaded(loaded) => {
                if let Some(saved) = saved
                    .as_ref()
                    .filter(|saved| saved.revision > loaded.version)
                {
                    return self.saved_pve(aid, saved, force, allow_stale).await;
                }
                let Ok(source) = ProfileSource::from_wire(&loaded.source, &loaded.aids) else {
                    phases.failure = Some(("upstream", "pve_invalid_source"));
                    return unavailable();
                };
                let mut stats = loaded.parsed["stats"].clone();
                let timestamp = source.updated().unwrap_or(0.0);
                stats["profileUpdatedAt"] = json!(timestamp);
                let capture = match loaded.parsed["pveDecision"]["state"].as_str() {
                    Some("store") if loaded.version > 0 => match self.schedule_capture(
                        Mode::Pve,
                        aid,
                        "pve-capture",
                        loaded.version,
                        Some(upstream.clone()),
                    ) {
                        CaptureAdmission::Queued => "queued",
                        CaptureAdmission::AtCapacity | CaptureAdmission::Closing => {
                            if let Some(saved) = saved.as_ref() {
                                return refresh_failed(
                                    self.saved_pve(aid, saved, force, allow_stale).await,
                                );
                            }
                            phases.failure = Some(("storage", "pve_capture_unavailable"));
                            return unavailable();
                        }
                    },
                    Some("skipped_before_cutoff") => "skipped_before_cutoff",
                    Some("skipped_missing_skill_date") => "skipped_missing_skill_date",
                    _ => {
                        phases.failure = Some(("upstream", "pve_invalid_decision"));
                        return unavailable();
                    }
                };
                let captured_at = if capture == "queued" {
                    json!(now_ms())
                } else {
                    Value::Null
                };
                self.pve_reply(
                    aid,
                    force,
                    allow_stale,
                    PvePortrait {
                        stats: &stats,
                        ids: loaded.aids.clone(),
                        source,
                        captured_at,
                        capture,
                    },
                )
                .await
            }
            _ if saved.is_some() => refresh_failed(
                self.saved_pve(aid, saved.as_ref().unwrap(), force, allow_stale)
                    .await,
            ),
            Upstream::Missing => {
                let mut data = json!({"code":"mode_profile_unavailable","error":"Profile mode is not available in the public cache"});
                let Ok(Ok(permit)) = tokio::time::timeout(
                    Duration::from_millis(250),
                    self.reads.clone().acquire_owned(),
                )
                .await
                else {
                    return Reply {
                        status: StatusCode::NOT_FOUND,
                        data,
                        public: false,
                        source: "upstream",
                    };
                };
                let players = self.players.clone();
                if let Ok(Some(summary)) = tokio::task::spawn_blocking(move || {
                    let _permit = permit;
                    pve_risk_sql::other_mode_summary(&players, aid)
                })
                .await
                {
                    data["profileSummary"] = summary;
                }
                Reply {
                    status: StatusCode::NOT_FOUND,
                    data,
                    public: false,
                    source: "upstream",
                }
            }
            Upstream::Unavailable => {
                phases.failure = Some(("upstream", "pve_upstream_unavailable"));
                unavailable()
            }
        }
    }

    async fn saved_pve(
        self: &Arc<Self>,
        aid: i64,
        stored: &pve_risk_sql::StoredPve,
        force: bool,
        allow_stale: bool,
    ) -> Reply {
        self.pve_reply(
            aid,
            force,
            allow_stale,
            PvePortrait {
                stats: &stored.stats,
                ids: stored.ids.clone(),
                source: ProfileSource::default(),
                captured_at: Value::Null,
                capture: "stored",
            },
        )
        .await
    }

    async fn pve_reply(
        self: &Arc<Self>,
        aid: i64,
        force: bool,
        allow_stale: bool,
        input: PvePortrait<'_>,
    ) -> Reply {
        let updated =
            tarkov_profile_parser::number(&input.stats["profileUpdatedAt"]).filter(|n| *n != 0.0);
        let version = updated.unwrap_or(0.0) as i64;
        let (risk, fresh) = match tokio::time::timeout(
            Duration::from_millis(250),
            self.risk_read.clone().acquire_owned(),
        )
        .await
        {
            Ok(Ok(permit)) => tokio::task::spawn_blocking(move || {
                let _permit = permit;
                player_risk::read_pve_profile(aid, version, allow_stale).unwrap_or_default()
            })
            .await
            .unwrap_or_default(),
            _ => (Value::Null, false),
        };
        if !fresh && input.capture == "stored" {
            self.schedule_mode_risk(Mode::Pve, aid);
        }
        let (mut reply, original) = persistent_profile_view::project_and_source(Portrait {
            aid,
            mode: "pve",
            cycle_id: CYCLE,
            profile: input.source,
            stats: input.stats.clone(),
            achievement_ids: input.ids.clone(),
            captured_at: input.captured_at,
            risk,
        });
        profile_enrichment::persistent(
            &self.app.storage,
            Some(&self.references),
            "pve",
            &mut reply["viewModel"],
        )
        .await;
        Reply::success(
            json!({"profile":original,"stats":input.stats,"achievementIds":input.ids,
            "profileUpdatedAt":updated,"identity":{"aid":aid,"mode":"pve","cycleId":CYCLE},
            "risk":reply["viewModel"]["risk"],"comparisonStats":reply["comparisonStats"],
            "capture":{"inserted":false,"status":input.capture},"freshness":reply["viewModel"]["freshness"],
            "viewModel":reply["viewModel"]}),
            !force,
            if input.capture == "stored" {
                "stored"
            } else {
                "upstream"
            },
        )
    }
}
