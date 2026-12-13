//! Native Regular branch of /api/player/profile.
use crate::{
    arena_profile_http::{Phases, Reply},
    compute::Worker,
    http::App,
    now_ms,
    persistent_profile_view::{self, Portrait, ProfileSource},
    player_risk, profile_enrichment,
    reference::Reference,
    regular_risk_sql,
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
type Flights = HashMap<(i64, bool), watch::Receiver<Option<Arc<Upstream>>>>;
pub(crate) struct Service {
    app: Arc<App>,
    worker: Worker,
    references: Reference,
    players: PathBuf,
    history: PathBuf,
    source: Option<Source>,
    fetch: Arc<Semaphore>,
    writes: Arc<Semaphore>,
    risk: Arc<Semaphore>,
    risk_read: Arc<Semaphore>,
    flights: Mutex<Flights>,
    scheduling: Mutex<HashSet<(i64, &'static str, i64)>>,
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
    pub(crate) fn new(app: Arc<App>, worker: Worker, references: Reference) -> Arc<Self> {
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
            writes: Arc::new(Semaphore::new(2)),
            risk: Arc::new(Semaphore::new(2)),
            risk_read: Arc::new(Semaphore::new(8)),
            flights: Mutex::default(),
            scheduling: Mutex::default(),
        })
    }

    async fn stored(&self, aid: i64) -> Result<Option<Value>, ()> {
        let result = self
            .worker
            .compute(json!({"kind":"stored_pvp_snapshot_v2","args":[aid]}))
            .await
            .map_err(|_| ())?
            .value;
        if result.is_null() {
            return Ok(None);
        }
        (result["aid"].as_i64() == Some(aid)
            && result["mode"] == "regular"
            && result["stats"]["nickname"].is_string())
        .then_some(Some(result))
        .ok_or(())
    }

    async fn load(&self, aid: i64, force: bool) -> Upstream {
        let Some(source) = &self.source else {
            return Upstream::Unavailable;
        };
        let Ok(Ok(_permit)) =
            tokio::time::timeout(Duration::from_secs(2), self.fetch.clone().acquire_owned()).await
        else {
            return Upstream::Unavailable;
        };
        let url = source.url_mode(Mode::Regular, aid);
        let upstream = if force {
            tracked_profile_sync::fetch(&source.client, &url).await
        } else {
            tracked_profile_sync::fetch_cached(&source.client, &url).await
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

    async fn upstream(self: &Arc<Self>, aid: i64, force: bool) -> Arc<Upstream> {
        let key = (aid, force);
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
                    let reply = state.load(aid, force).await;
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

    async fn capture(self: &Arc<Self>, aid: i64, snapshot: &Fetched) {
        if snapshot.version <= 0 {
            return;
        }
        let Ok(Ok(_permit)) =
            tokio::time::timeout(Duration::from_secs(2), self.writes.clone().acquire_owned()).await
        else {
            return;
        };
        let raw = snapshot.source.clone();
        let job = Job {
            progression: self.history.clone(),
            players: self.players.clone(),
            mode: Mode::Regular,
            aid,
            expected: snapshot.version,
        };
        let persisted =
            tokio::task::spawn_blocking(move || tracked_profile_sync::sync_raw(&job, &raw).is_ok())
                .await
                .unwrap_or(false);
        if persisted {
            self.schedule_risk(aid);
        }
    }

    fn schedule_risk(self: &Arc<Self>, aid: i64) {
        self.background(aid, "risk", 0, move |state| async move {
            let Ok(Ok(_permit)) =
                tokio::time::timeout(Duration::from_secs(2), state.risk.clone().acquire_owned())
                    .await
            else {
                return;
            };
            let _ = regular_risk_sql::refresh_with_worker(&state.worker, aid, now_ms(), true).await;
        });
    }

    fn schedule_refresh(self: &Arc<Self>, aid: i64) {
        self.background(aid, "refresh", 0, move |state| async move {
            if let Upstream::Loaded(loaded) = state.upstream(aid, true).await.as_ref() {
                state.capture(aid, loaded).await;
            }
        });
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
        let stored = self.stored(aid).await;
        phases.store = Some(storage_started.elapsed().as_millis() as u64);
        let saved = match stored {
            Ok(saved) => saved,
            Err(()) => {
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
                self.schedule_refresh(aid);
            }
            return self.saved_reply(aid, saved, force).await;
        }
        let source_started = Instant::now();
        let upstream = self.upstream(aid, force).await;
        phases.profile = Some(source_started.elapsed().as_millis() as u64);
        match upstream.as_ref() {
            Upstream::Loaded(current) => {
                if let Some(old) = saved.as_ref().filter(|saved| {
                    saved["upstreamUpdatedAt"].as_i64().unwrap_or(0) > current.version
                }) {
                    return self.saved_reply(aid, old, force).await;
                }
                let Ok(profile) = ProfileSource::from_raw(&current.source) else {
                    return Reply {
                        status: StatusCode::BAD_GATEWAY,
                        data: json!({"error":"Failed to fetch player profile","identity":identity}),
                        public: false,
                        source: "upstream",
                    };
                };
                let original =
                    serde_json::from_str::<Value>(current.source.get()).unwrap_or_default();
                let stats = current.parsed["stats"].clone();
                let updated_at =
                    tarkov_profile_parser::number(&original["updated"]).filter(|n| *n != 0.0);
                let body = self
                    .render(aid, &stats, profile, current.aids.clone(), Value::Null)
                    .await;
                let publish = upstream.clone();
                self.background(aid, "capture", current.version, move |state| async move {
                    if let Upstream::Loaded(loaded) = publish.as_ref() {
                        state.capture(aid, loaded).await;
                    }
                });
                Reply::success(
                    json!({"profile":original,"stats":stats,"achievementIds":current.aids,
                    "profileUpdatedAt":updated_at,"identity":identity,"risk":body["viewModel"]["risk"],
                    "comparisonStats":body["comparisonStats"],"viewModel":body["viewModel"]}),
                    !force,
                    "upstream",
                )
            }
            Upstream::Missing | Upstream::Unavailable if saved.is_some() => {
                self.saved_reply(aid, saved.as_ref().unwrap(), force).await
            }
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
    ) -> Value {
        let updated = stats["profileUpdatedAt"].as_i64().unwrap_or(0);
        let parser = stats["pvpStatsParserVersion"].as_i64().unwrap_or(0);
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
        let mut result = persistent_profile_view::project(&Portrait {
            aid,
            mode: "regular",
            cycle_id: CYCLE,
            profile,
            stats: stats.clone(),
            achievement_ids,
            captured_at,
            risk,
        });
        profile_enrichment::persistent(
            &self.app.storage,
            Some(&self.references),
            "regular",
            &mut result["viewModel"],
        )
        .await;
        result
    }

    async fn saved_reply(self: &Arc<Self>, aid: i64, saved: &Value, force: bool) -> Reply {
        let stats = &saved["stats"];
        let ids = serde_json::from_value(saved["achievementIds"].clone()).unwrap_or_default();
        let body = self
            .render(
                aid,
                stats,
                ProfileSource::default(),
                ids,
                saved["capturedAt"].clone(),
            )
            .await;
        if body["viewModel"]["risk"].is_null() {
            self.schedule_risk(aid);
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
