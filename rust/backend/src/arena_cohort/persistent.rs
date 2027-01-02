//! Native Regular/PvE comparison HTTP: resolve public stats, then use the
//! existing bounded Rust cohort worker. Never call Next or write a profile.
use crate::{
    arena,
    compute::{Computed, Failure, Kind},
    config,
    http::{App, Report, Timing},
    leaderboard::preview::persistent::latest,
    snapshot_normalization::Mode,
    tarkov_profile_parser, tarkov_xp_reference, tracked_profile_sync,
};
use axum::{
    http::{HeaderMap, HeaderValue, StatusCode},
    response::Response,
};
use rusqlite::{Connection, OpenFlags};
use serde_json::{Value, json};
use std::{
    env,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::sync::Semaphore;

pub(super) struct Service {
    app: Arc<App>,
    client: reqwest::Client,
    slots: Semaphore,
    pve_reads: super::pve_reads::PveReads,
    #[cfg(debug_assertions)]
    fixture: Option<url::Url>,
}
#[derive(Clone, Copy)]
struct Input {
    aid: i64,
    mode: Mode,
    statistic: &'static str,
    period: &'static str,
}
impl Input {
    fn name(self) -> &'static str {
        match self.mode {
            Mode::Regular => "regular",
            Mode::Pve => "pve",
        }
    }
    fn identity(self) -> Value {
        json!({"aid":self.aid,"mode":self.name(),"cycleId":"persistent"})
    }
    fn worker(self, stats: &Value) -> Result<Value, Failure> {
        let mandatory = |key| {
            stats
                .get(key)
                .and_then(|v| {
                    if v.is_null() {
                        Some(0.)
                    } else if v == true {
                        Some(1.)
                    } else if v == false {
                        Some(0.)
                    } else {
                        v.as_f64().or_else(|| v.as_str().and_then(arena::number))
                    }
                })
                .filter(|n| n.is_finite())
                .ok_or_else(|| {
                    failure("invalid_profile", "Comparison profile counters unavailable")
                })
        };
        let hours = mandatory("hoursPlayed")?;
        let raids = mandatory("pmcRaids")?;
        let per_raid = crate::persistent_profile_view::killed_pmc_per_raid(stats);
        let pmc_kd = if stats["pvpStatsKnown"] == true {
            stats["pmcKdRatio"].clone()
        } else {
            Value::Null
        };
        let metrics = json!({"kd_ratio":stats["kdRatio"],"pmc_kd_ratio":pmc_kd,"kills_per_raid":stats["killsPerRaid"],
            "killed_pmc_per_raid":per_raid,"pmc_survival_rate":stats["pmcSurvivalRate"],
            "longest_win_streak":stats["longestWinStreak"],"level":stats["level"]});
        Ok(
            json!({"kind":"persistent","mode":self.name(),"args":[hours,raids,self.aid,"hours",self.statistic,self.period,metrics]}),
        )
    }
}
enum Parsed {
    Ready(Input),
    Invalid(&'static str, Option<&'static str>),
}
fn parse(raw: &str) -> Parsed {
    let params = config::query(raw);
    let get = |key| params.get(key).map(String::as_str);
    let (mode, name) = match get("mode").unwrap_or("regular") {
        "regular" => (Mode::Regular, "regular"),
        "pve" => (Mode::Pve, "pve"),
        "seasonal" => {
            let cycle = get("cycle").and_then(config::cycle);
            if cycle.is_none_or(|c| c == "persistent") {
                return Parsed::Invalid("Invalid cycle", Some("seasonal"));
            }
            if !matches!(get("statistic"), None | Some("median" | "trimmed_mean")) {
                return Parsed::Invalid("Invalid statistic", Some("seasonal"));
            }
            if !matches!(get("period"), None | Some("all")) {
                return Parsed::Invalid("Invalid period", Some("seasonal"));
            }
            return Parsed::Invalid(
                "Seasonal comparison uses /api/seasonal/cohort",
                Some("seasonal"),
            );
        }
        _ => return Parsed::Invalid("Invalid game mode", None),
    };
    if !matches!(get("cycle"), None | Some(""))
        && get("cycle").map(config::trim) != Some("persistent")
    {
        return Parsed::Invalid("Invalid cycle", Some(name));
    }
    let statistic = match get("statistic") {
        None | Some("trimmed_mean") => "trimmed_mean",
        Some("median") => "median",
        _ => return Parsed::Invalid("Invalid statistic", Some(name)),
    };
    let period = match get("period") {
        None | Some("all") => "all",
        Some("90d") => "90d",
        _ => return Parsed::Invalid("Invalid period", Some(name)),
    };
    let Some(aid) = get("aid")
        .and_then(arena::number)
        .filter(|n| (1. ..=9_007_199_254_740_991.).contains(n) && n.fract() == 0.)
        .map(|n| n as i64)
    else {
        return Parsed::Invalid("aid is required and must be a positive integer", Some(name));
    };
    Parsed::Ready(Input {
        aid,
        mode,
        statistic,
        period,
    })
}
fn failure(reason: &'static str, message: &'static str) -> Failure {
    Failure {
        reason,
        message: message.into(),
    }
}

impl Service {
    pub(super) fn new(app: Arc<App>) -> Result<Self, reqwest::Error> {
        #[cfg(debug_assertions)]
        let fixture = env::var("RUST_TEST_COHORT_PUBLIC_PROFILE_BASE")
            .ok()
            .and_then(|text| url::Url::parse(&text).ok())
            .filter(|u| {
                u.scheme() == "http"
                    && u.host_str() == Some("127.0.0.1")
                    && u.port().is_some()
                    && u.username().is_empty()
                    && u.password().is_none()
                    && u.path() == "/"
                    && u.query().is_none()
                    && u.fragment().is_none()
            });
        #[cfg(debug_assertions)]
        let client = if fixture.is_some() {
            reqwest::Client::builder()
                .no_proxy()
                // Match the profile transport. The fixture deadline belongs to this waiter.
                .timeout(Duration::from_secs(8))
                .redirect(reqwest::redirect::Policy::none())
                .build()?
        } else {
            tarkov_xp_reference::client()?
        };
        #[cfg(not(debug_assertions))]
        let client = tarkov_xp_reference::client()?;
        Ok(Self {
            app,
            client,
            slots: Semaphore::new(4),
            pve_reads: Default::default(),
            #[cfg(debug_assertions)]
            fixture,
        })
    }
    fn upstream_url(&self, input: Input) -> String {
        #[cfg(debug_assertions)]
        if let Some(base) = &self.fixture {
            let path = match input.mode {
                Mode::Regular => "profile",
                Mode::Pve => "pve",
            };
            return format!("{base}{path}/{}.json", input.aid);
        }
        tracked_profile_sync::url(input.mode, input.aid)
    }
    async fn read_profile(
        &self,
        input: Input,
    ) -> Result<tracked_profile_sync::Profile, tracked_profile_sync::ReadError> {
        let url = self.upstream_url(input);
        let read = async {
            match input.mode {
                Mode::Pve => {
                    tracked_profile_sync::fetch_cached_classified(&self.client, &url).await
                }
                Mode::Regular => self
                    .app
                    .profile_reads
                    .fetch(input.mode, &self.client, url)
                    .await
                    .map_err(tracked_profile_sync::ReadError::Other),
            }
        };
        #[cfg(debug_assertions)]
        if self.fixture.is_some() {
            return tokio::time::timeout(Duration::from_secs(2), read)
                .await
                .unwrap_or(Err(tracked_profile_sync::ReadError::Temporary(
                    "public profile request timed out",
                )));
        }
        read.await
    }
    async fn upstream(&self, input: Input) -> Result<Value, Failure> {
        let read = self.read_profile(input);
        let source = match input.mode {
            Mode::Pve => self.pve_reads.fetch(input.aid, read).await,
            Mode::Regular => read.await.map(Arc::new).map_err(|_| "profile_upstream"),
        }
        .map_err(|reason| failure(reason, "Public comparison profile unavailable"))?;
        let tracked_profile_sync::Profile::Found(raw) = source.as_ref() else {
            return Err(failure(
                "profile_unavailable",
                "Profile is not available for comparison",
            ));
        };
        let row: Value = serde_json::from_str(raw.get())
            .map_err(|_| failure("invalid_profile", "Invalid public comparison profile"))?;
        if tarkov_profile_parser::number(&row["aid"]) != Some(input.aid as f64)
            || !row["info"].is_object()
            || (matches!(input.mode, Mode::Pve)
                && (!row["pmcStats"]["eft"].is_object() || !row["skills"]["Common"].is_array()))
        {
            return Err(failure(
                "invalid_profile",
                "Public comparison profile identity mismatch",
            ));
        }
        // The legacy live cohort path supplies an empty XP table: level remains 0.
        tarkov_profile_parser::parse(&row, &[])
            .map(|mut payload| payload["stats"].take())
            .map_err(|_| failure("invalid_profile", "Invalid public comparison profile"))
    }
    async fn load(&self, input: Input) -> Result<Computed, Failure> {
        let _slot = self
            .slots
            .try_acquire()
            .map_err(|_| failure("queue_full", "Comparison storage is busy"))?;
        let stats = tokio::task::spawn_blocking(move || {
            let path = env::var_os("SQLITE_PATH")
                .filter(|p| !p.is_empty())
                .unwrap_or_else(|| "/data/players.db".into());
            let db = Connection::open_with_flags(
                path,
                OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
            )
            .map_err(|_| failure("storage_unavailable", "Comparison storage unavailable"))?;
            db.busy_timeout(Duration::from_millis(250))
                .map_err(|_| failure("storage_unavailable", "Comparison storage unavailable"))?;
            let table = match input.mode {
                Mode::Regular => "players",
                Mode::Pve => "mode_players",
            };
            let ready: bool = db
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name=?1 AND type='table')",
                    [table],
                    |row| row.get(0),
                )
                .map_err(|_| failure("storage_unavailable", "Comparison storage unavailable"))?;
            if !ready {
                return Err(failure(
                    "storage_unavailable",
                    "Comparison storage unavailable",
                ));
            }
            Ok(latest(input.name(), input.aid).ok().flatten())
        })
        .await
        .map_err(|_| failure("storage_unavailable", "Comparison storage unavailable"))??;
        let stats = match stats {
            Some(stats) => stats,
            None => self.upstream(input).await?,
        };
        self.app.cache.compute_uncached(input.worker(&stats)?).await
    }
}

pub(super) async fn respond(service: Arc<Service>, raw: &str, headers: &HeaderMap) -> Response {
    let start = Instant::now();
    let input = match parse(raw) {
        Parsed::Invalid(msg, mode) => {
            let timing = Timing::new(mode.unwrap_or(""), headers);
            let response = timing.finish(
                &service.app,
                Report {
                    status: 400,
                    outcome: "invalid",
                    ..Report::default()
                },
                json!({"error":msg}),
                false,
                None,
            );
            return with_timing(response, start, None, None);
        }
        Parsed::Ready(input) => input,
    };
    let mut timing = Timing::new(input.name(), headers);
    timing.aid = Some(input.aid);
    let key = serde_json::to_string(&json!([
        "cohort",
        "persistent-v2",
        input.name(),
        input.aid,
        input.statistic,
        input.period
    ]))
    .expect("scalar key");
    let expected = json!({"kind":"persistent","mode":input.name(),"args":[0,0,input.aid,"hours",input.statistic,input.period]});
    let service_job = service.clone();
    let loaded = service
        .app
        .cache
        .load_custom(
            key.clone(),
            key,
            crate::now_ms(),
            60_000.,
            move |value, _restored| Kind::PersistentCohort.valid(value, &expected),
            async move { service_job.load(input).await },
        )
        .await;
    match loaded {
        Ok(loaded) => {
            let mut result = loaded.value;
            result["statistic"] = json!(input.statistic);
            result["period"] = json!(input.period);
            let meta = Report {
                status: 200,
                outcome: "success",
                cache: Some(loaded.cache),
                source: match result["strategy"].as_str() {
                    Some("matched") => Some("matched"),
                    Some("population") => Some("population"),
                    _ => None,
                },
                storage: Some("sqlite"),
                cohort_ms: Some(start.elapsed().as_millis() as u64),
                phases: loaded.phases,
                ..Report::default()
            };
            let elapsed = meta.cohort_ms;
            let response = timing.finish(
                &service.app,
                meta,
                result,
                true,
                Some((loaded.stale, loaded.generated_at)),
            );
            with_timing(response, start, elapsed, loaded.phases)
        }
        Err(err) => {
            let missing = err.reason == "profile_unavailable";
            let (status, code, message, outcome) = if missing {
                (
                    StatusCode::NOT_FOUND,
                    "profile_unavailable",
                    "Profile is not available for comparison",
                    "not_found",
                )
            } else {
                (
                    StatusCode::SERVICE_UNAVAILABLE,
                    "comparison_unavailable",
                    "Failed to compute comparison cohort",
                    "error",
                )
            };
            let elapsed = Some(start.elapsed().as_millis() as u64);
            let response = timing.finish(
                &service.app,
                Report {
                    status: status.as_u16(),
                    outcome,
                    storage: Some(if err.reason == "storage_unavailable" {
                        "unavailable"
                    } else {
                        "sqlite"
                    }),
                    cohort_ms: elapsed,
                    failure: Some(err.reason),
                    ..Report::default()
                },
                json!({"identity":input.identity(),"code":code,"error":message}),
                true,
                None,
            );
            with_timing(response, start, elapsed, None)
        }
    }
}

fn with_timing(
    mut response: Response,
    start: Instant,
    cohort: Option<u64>,
    phases: Option<(u64, u64)>,
) -> Response {
    let (queue, worker) = phases.unwrap_or_default();
    let mut measurements = [
        ("cohort", cohort.unwrap_or_default()),
        ("queue", queue),
        ("worker", worker),
    ]
    .into_iter()
    .filter(|(_, ms)| *ms > 0)
    .map(|(phase, ms)| format!("{phase};dur={ms}"))
    .collect::<Vec<_>>();
    measurements.push(format!("total;dur={}", start.elapsed().as_millis()));
    response.headers_mut().insert(
        "server-timing",
        HeaderValue::from_str(&measurements.join(", ")).expect("numeric timing"),
    );
    response
}

#[cfg(test)]
mod exact_tests {
    use super::*;
    #[test]
    fn exact_pmc_percentile_target_rejects_unknown_and_invalid_values() {
        let input = Input {
            aid: 1,
            mode: Mode::Regular,
            statistic: "median",
            period: "all",
        };
        let mut stats = json!({"hoursPlayed":100,"pmcRaids":10,"pvpStatsVersion":1,"pvpStatsKnown":true,"pmcKilledPmc":0});
        let target =
            |stats: &Value| input.worker(stats).unwrap()["args"][6]["killed_pmc_per_raid"].clone();
        assert_eq!(target(&stats), 0.0);
        stats["pvpStatsKnown"] = json!(false);
        stats["pmcKilledPmc"] = json!(5);
        assert!(target(&stats).is_null());
        stats["pvpStatsKnown"] = json!(true);
        for bad in [json!(-1), json!("5"), Value::Null] {
            stats["pmcKilledPmc"] = bad;
            assert!(target(&stats).is_null());
        }
    }
}
