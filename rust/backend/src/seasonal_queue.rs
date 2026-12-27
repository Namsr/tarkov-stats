use crate::{
    now_ms, pve_feed,
    pve_queue::{numeric, stop},
    seasonal_capture, seasonal_lifecycle,
    seasonal_operator::Cycle,
    tracked_profile_sync::{self, Profile},
    tracked_pve_http::{self, Source},
};
use rusqlite::{Connection, OpenFlags, OptionalExtension, params};
use serde::Serialize;
use std::{
    env,
    error::Error,
    path::{Path, PathBuf},
    time::Duration,
};
use tokio::time::{self, Instant};
type Result<T> = std::result::Result<T, Box<dyn Error>>;
const DAY: i64 = 86_400_000;
pub(crate) const SCHEMA:&str="
CREATE TABLE IF NOT EXISTS seasonal_profile_sync_queue(
 cycle_id TEXT NOT NULL, aid INTEGER NOT NULL, feed_updated_at INTEGER NOT NULL,
 status TEXT NOT NULL CHECK(status IN ('pending','completed','not_found','error','superseded')),
 attempts INTEGER NOT NULL DEFAULT 0,http_status INTEGER,error TEXT,last_run_id TEXT,updated_at INTEGER NOT NULL,
 PRIMARY KEY(cycle_id,aid,feed_updated_at));
CREATE INDEX IF NOT EXISTS idx_seasonal_profile_sync_queue_ready ON seasonal_profile_sync_queue(cycle_id,status,feed_updated_at,aid);
CREATE INDEX IF NOT EXISTS idx_seasonal_profile_sync_queue_fresh ON seasonal_profile_sync_queue(feed_updated_at DESC,aid) WHERE status='pending';
CREATE INDEX IF NOT EXISTS idx_seasonal_profile_sync_queue_debt ON seasonal_profile_sync_queue(updated_at,aid) WHERE status IN ('pending','error');
CREATE TABLE IF NOT EXISTS seasonal_profile_sync_meta(cycle_id TEXT NOT NULL,key TEXT NOT NULL,value TEXT NOT NULL,PRIMARY KEY(cycle_id,key));
CREATE TABLE IF NOT EXISTS seasonal_profile_sync_lease(cycle_id TEXT PRIMARY KEY,owner TEXT NOT NULL,heartbeat_at INTEGER NOT NULL);";
pub(crate) struct Settings {
    pub(crate) path: PathBuf,
    players: PathBuf,
    pub(crate) budget: Duration,
    pub(crate) timeout: Duration,
    pub(crate) attempts: usize,
    spacing: Duration,
    lease_age: i64,
}
impl Settings {
    pub(crate) fn load(path: PathBuf, players: PathBuf) -> Result<Self> {
        let budget = numeric("SEASONAL_FEED_MAX_RUN_MS", 780_000, 60_000, DAY as u64)?;
        let deadline = env::var("PROFILE_QUEUE_DEADLINE_MS")
            .ok()
            .filter(|s| !s.is_empty())
            .map(|s| s.parse::<i64>())
            .transpose()?;
        if deadline.is_some_and(|d| !(1..=9_007_199_254_740_991).contains(&d)) {
            return Err("invalid PROFILE_QUEUE_DEADLINE_MS".into());
        }
        let budget = deadline.map_or(budget, |d| {
            budget.min(d.saturating_sub(now_ms()).max(0) as u64)
        });
        Ok(Self {
            path,
            players,
            budget: Duration::from_millis(budget),
            timeout: Duration::from_millis(numeric(
                "SEASONAL_FEED_TIMEOUT_MS",
                30_000,
                1000,
                300_000,
            )?),
            attempts: numeric("SEASONAL_FEED_MAX_RETRIES", 3, 0, 10)? + 1,
            spacing: Duration::from_secs_f64(1.0 / numeric("SEASONAL_FEED_RPS", 2.0, 0.1, 20.0)?),
            lease_age: numeric("SEASONAL_FEED_LEASE_MS", 1_800_000, 60_000, DAY)?,
        })
    }
}
#[derive(Debug)]
pub(crate) struct LeaseLost;
impl std::fmt::Display for LeaseLost {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Seasonal profile sync lease was lost")
    }
}
impl Error for LeaseLost {}
pub(crate) struct Lease {
    pub(crate) db: Connection,
    pub(crate) cycle: String,
    owner: String,
    age: i64,
}
impl Lease {
    pub(crate) fn take(settings: &Settings, cycle: &str) -> Result<Self> {
        let db = Connection::open_with_flags(
            &settings.path,
            OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        db.busy_timeout(Duration::from_millis(250))?;
        db.prepare("SELECT aid,confirmed_banned,profile_updated_at FROM player_profiles LIMIT 0")?;
        db.prepare("SELECT aid,profile_updated_at FROM progression_snapshots LIMIT 0")?;
        db.prepare("SELECT aid FROM excluded_players LIMIT 0")?;
        db.execute_batch(SCHEMA)?;
        let owner = pve_feed::token()?;
        let at = now_ms();
        if db.execute("INSERT INTO seasonal_profile_sync_lease VALUES(?1,?2,?3)
           ON CONFLICT(cycle_id) DO UPDATE SET owner=excluded.owner,heartbeat_at=excluded.heartbeat_at
            WHERE heartbeat_at<?4",
           params![cycle,owner,at,at-settings.lease_age])?!=1{return Err("another Seasonal profile sync is active".into());}
        Ok(Self {
            db,
            cycle: cycle.to_owned(),
            owner,
            age: settings.lease_age,
        })
    }
    pub(crate) fn transaction(&mut self) -> Result<rusqlite::Transaction<'_>> {
        let tx = self
            .db
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        Self::checked(&tx, &self.cycle, &self.owner, self.age)?;
        Ok(tx)
    }
    pub(crate) fn guard(&self, db: &Connection) -> Result<()> {
        Self::checked(db, &self.cycle, &self.owner, self.age)
    }
    fn checked(db: &Connection, cycle: &str, owner: &str, age: i64) -> Result<()> {
        let at = now_ms();
        let present: bool = db.query_row(
            "SELECT EXISTS(SELECT 1 FROM seasonal_profile_sync_lease
           WHERE cycle_id=?1 AND owner=?2 AND heartbeat_at BETWEEN ?3 AND ?4)",
            params![cycle, owner, at - age, at],
            |r| r.get(0),
        )?;
        if !present {
            return Err(LeaseLost.into());
        }
        Ok(())
    }
    pub(crate) fn beat(&self) -> Result<()> {
        let at = now_ms();
        if self.db.execute(
            "UPDATE seasonal_profile_sync_lease SET heartbeat_at=?1
           WHERE cycle_id=?2 AND owner=?3 AND heartbeat_at BETWEEN ?4 AND ?1",
            params![at, self.cycle, self.owner, at - self.age],
        )? != 1
        {
            return Err(LeaseLost.into());
        }
        Ok(())
    }
    fn next(&self, n: usize) -> Result<Option<(i64, i64)>> {
        let cutoff = now_ms() - DAY;
        let fresh = || {
            self.db.query_row("SELECT q.aid,q.feed_updated_at FROM seasonal_profile_sync_queue q INDEXED BY idx_seasonal_profile_sync_queue_fresh
          WHERE q.cycle_id=?1 AND q.status='pending' AND q.feed_updated_at>=?2 AND q.last_run_id IS NOT ?3
          AND NOT EXISTS(SELECT 1 FROM excluded_players e WHERE e.aid=q.aid)
          ORDER BY q.feed_updated_at DESC,q.aid LIMIT 1",params![self.cycle,cutoff,self.owner],|r|Ok((r.get(0)?,r.get(1)?))).optional()
        };
        let debt = || {
            self.db.query_row("SELECT q.aid,q.feed_updated_at FROM seasonal_profile_sync_queue q INDEXED BY idx_seasonal_profile_sync_queue_debt
          WHERE q.cycle_id=?1 AND q.status IN ('pending','error') AND NOT(q.status='pending' AND q.feed_updated_at>=?2)
          AND q.last_run_id IS NOT ?3 AND NOT EXISTS(SELECT 1 FROM excluded_players e WHERE e.aid=q.aid)
          ORDER BY q.updated_at,q.aid LIMIT 1",params![self.cycle,cutoff,self.owner],|r|Ok((r.get(0)?,r.get(1)?))).optional()
        };
        let result = if n % 5 == 4 {
            match debt()? {
                Some(x) => Some(x),
                None => fresh()?,
            }
        } else {
            match fresh()? {
                Some(x) => Some(x),
                None => debt()?,
            }
        };
        Ok(result)
    }
    fn save(&self, aid: i64, target: i64, result: &Outcome) -> Result<()> {
        let at = now_ms();
        let n=self.db.execute("UPDATE seasonal_profile_sync_queue SET status=?1,attempts=attempts+?2,
           http_status=?3,error=?4,last_run_id=?5,updated_at=?6
           WHERE cycle_id=?7 AND aid=?8 AND feed_updated_at=?9 AND status IN ('pending','error')
           AND EXISTS(SELECT 1 FROM seasonal_profile_sync_lease l WHERE l.cycle_id=?7 AND l.owner=?5 AND l.heartbeat_at BETWEEN ?10 AND ?6)",
           params![result.kind,result.attempts as i64,result.status,result.error,self.owner,at,self.cycle,aid,target,at-self.age])?;
        if n == 0 {
            self.guard(&self.db)?;
        }
        Ok(())
    }
}
impl Drop for Lease {
    fn drop(&mut self) {
        let _ = self.db.execute(
            "DELETE FROM seasonal_profile_sync_lease WHERE cycle_id=?1 AND owner=?2",
            params![self.cycle, self.owner],
        );
    }
}
// A freshly serialized account can still have activity only in the previous wipe.
// Retire that specific version, without swallowing stale responses or wrong accounts.
fn outside_untar(cycle: &str, raw: &str, aid: i64, target: i64, now: i64) -> bool {
    if cycle != "untar-control-s2" {
        return false;
    }
    let Ok(data) = serde_json::from_str::<serde_json::Value>(raw) else {
        return false;
    };
    data["aid"] == aid
        && crate::tarkov_profile_parser::profile_updated_at(&data["updated"])
            .is_some_and(|at| (target..=now).contains(&at))
}

#[test]
fn outside_untar_preserves_queue_skip_but_http_rejects_malformed_profiles() {
    use crate::seasonal_wire::{Contract, Options, parse, parse_for_account};
    use serde_json::{Value, json};

    let cycle = "untar-control-s2";
    let start = crate::seasonal_probe::UNTAR_START;
    let opt = Options::collector(cycle.into(), start, None, Contract::DirectProfile);
    let mut raw: Value = serde_json::from_str(include_str!(
        "../../../tests/fixtures/seasonal-direct-profile.json"
    ))
    .unwrap();
    let aid = raw["aid"].as_i64().unwrap();
    // Fresh feed version, but only pre-UNTAR activity in the profile.
    raw["updated"] = json!(start + 1000);
    for missing_name in [true, false] {
        let mut bad = raw.clone();
        if missing_name {
            bad["info"].as_object_mut().unwrap().remove("nickname");
        } else {
            bad["pmcStats"]["eft"]["totalInGameTime"] = json!("broken");
        }
        assert_eq!(parse(&bad, &opt).unwrap_err().0, "outside_season");
        assert!(outside_untar(
            cycle,
            &bad.to_string(),
            aid,
            start + 1000,
            start + 2000
        ));
        assert_eq!(
            parse_for_account(&bad, &opt, aid).unwrap_err().0,
            "invalid_payload"
        );
        assert_eq!(
            parse_for_account(&bad, &opt, aid + 1).unwrap_err().0,
            "account_mismatch"
        );
        bad["skills"]["Common"] = json!([]);
        bad["achievements"] = json!({});
        assert_eq!(parse(&bad, &opt).unwrap_err().0, "invalid_payload");
    }
}

#[test]
fn outside_untar_requires_the_requested_account_and_version() {
    let raw = r#"{"aid":12,"updated":1798328387491}"#;
    let id = "untar-control-s2";
    let at = 1_798_328_387_491;
    assert!(outside_untar(id, raw, 12, at, at));
    assert!(!outside_untar(id, raw, 13, at, at));
    assert!(!outside_untar(id, raw, 12, at + 1, at + 2));
    assert!(!outside_untar(id, raw, 12, at - 2, at - 1));
    assert!(!outside_untar("kord-breach-s1", raw, 12, at, at));
}

struct Outcome {
    kind: &'static str,
    attempts: usize,
    status: u16,
    error: Option<&'static str>,
    inserted: bool,
}
impl Outcome {
    fn classified(kind: &'static str, attempts: usize, status: u16) -> Self {
        Self {
            kind,
            attempts,
            status,
            error: None,
            inserted: false,
        }
    }
    fn failed(attempts: usize, status: u16, error: &'static str) -> Self {
        Self {
            kind: "error",
            attempts,
            status,
            error: Some(error),
            inserted: false,
        }
    }
}
#[derive(Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Summary {
    attempted: usize,
    completed: usize,
    not_found: usize,
    superseded: usize,
    errors: usize,
    new_snapshots: usize,
    stop_reason: Option<&'static str>,
}
pub(crate) async fn drain(
    settings: &Settings,
    cycle: &Cycle,
    lease: &Lease,
    source: &Source,
    until: Instant,
) -> Result<Summary> {
    let mut summary = Summary::default();
    let mut next_fetch = Instant::now();
    let fence = |db: &Connection| lease.guard(db);
    let signal = stop();
    tokio::pin!(signal);
    let timeout = until
        .saturating_duration_since(Instant::now())
        .min(Duration::from_secs(8));
    if time::timeout(
        timeout,
        crate::seasonal_perks::collect_catalog(&settings.path, cycle, source),
    )
    .await
    .ok()
    .flatten()
    .is_none()
    {
        eprintln!(
            "Seasonal catalog unavailable or not bound to this cycle; snapshot IDs are still captured"
        );
    }
    'work: loop {
        tokio::select! {
            biased;
            _ = &mut signal => {summary.stop_reason=Some("signal"); break;},
            _ = tokio::task::yield_now() => {}
        }

        if Instant::now() >= until {
            summary.stop_reason = Some("max_run_ms");
            break;
        }
        let Some((aid, target)) = lease.next(summary.attempted)? else {
            summary.stop_reason = Some("queue_exhausted");
            break;
        };
        lease.beat()?;
        summary.attempted += 1;
        let saved=lease.db.query_row("SELECT profile_updated_at FROM progression_snapshots
          WHERE mode='seasonal' AND cycle_id=?1 AND aid=?2 ORDER BY profile_updated_at DESC LIMIT 1",
          params![lease.cycle,aid],|r|r.get::<_,i64>(0)).optional()?.unwrap_or_default();
        let result = if saved >= target {
            Outcome::classified(
                if saved == target {
                    "completed"
                } else {
                    "superseded"
                },
                0,
                200,
            )
        } else {
            let Some(url) = cycle.url(aid) else {
                return Err("Seasonal public source is not configured".into());
            };
            let url = source.seasonal_profile_url(url);
            let mut outcome = Outcome::failed(0, 502, "Seasonal profile fetch failed");
            for attempt in 1..=settings.attempts {
                if next_fetch >= until {
                    summary.stop_reason = Some("max_run_ms");
                    break 'work;
                }
                tokio::select! {
                    biased;
                    _=&mut signal=>{summary.stop_reason=Some("signal");break 'work;},
                    _=time::sleep_until(next_fetch)=>{}
                };
                lease.beat()?;
                let at = Instant::now();
                let remaining = until.saturating_duration_since(at);
                if remaining.is_zero() {
                    summary.stop_reason = Some("max_run_ms");
                    break 'work;
                }
                next_fetch = at + settings.spacing;
                let raw = tokio::select! {
                    biased;
                    _=&mut signal=>{summary.stop_reason=Some("signal");break 'work;},
                    _=time::sleep_until(until)=>{summary.stop_reason=Some("max_run_ms");break 'work;},
                    result=time::timeout(remaining.min(settings.timeout),tracked_profile_sync::fetch(&source.client,&url))=>result,
                };
                match raw {
                    Ok(Ok(Profile::Missing)) => {
                        outcome = Outcome::classified("not_found", attempt, 404);
                        break;
                    }
                    Ok(Ok(Profile::Found(raw))) => {
                        let input = serde_json::from_str(raw.get());
                        let at = now_ms();
                        let saved =
                            input
                                .map_err(|e| Box::new(e) as Box<dyn Error>)
                                .and_then(|input| {
                                    seasonal_lifecycle::trusted(&settings.players, aid).and_then(
                                        |hours| {
                                            seasonal_capture::store(
                                                &settings.path,
                                                &input,
                                                &cycle.options(),
                                                aid,
                                                target,
                                                at,
                                                Some(seasonal_capture::Lifecycle {
                                                    hours,
                                                    fence: Some(&fence),
                                                    finish: None,
                                                }),
                                            )
                                        },
                                    )
                                });
                        match saved {
                            Ok(v) if v["ok"] == true => {
                                let inserted = v["capture"]["inserted"] == true;
                                if inserted {
                                    tracked_profile_sync::mark_average_dirty(
                                        &format!("seasonal:{}", lease.cycle),
                                        at,
                                    );
                                }
                                outcome = Outcome::classified(
                                    if v["profileUpdatedAt"] == target {
                                        "completed"
                                    } else {
                                        "superseded"
                                    },
                                    attempt,
                                    200,
                                );
                                outcome.inserted = inserted;
                                break;
                            }
                            Ok(v)
                                if v["code"] == "outside_season"
                                    && outside_untar(&lease.cycle, raw.get(), aid, target, at) =>
                            {
                                outcome = Outcome::classified("superseded", attempt, 200);
                                break;
                            }
                            Ok(v) if v["code"] == "version_mismatch" => {
                                outcome = Outcome::classified("superseded", attempt, 409);
                                break;
                            }
                            Ok(v)
                                if matches!(
                                    v["code"].as_str(),
                                    Some("cycle_unavailable" | "cycle_changed")
                                ) =>
                            {
                                return Err(
                                    "configured Seasonal cycle changed during collection".into()
                                );
                            }
                            Ok(_) => {
                                outcome = Outcome::failed(
                                    attempt,
                                    502,
                                    "Seasonal profile payload failed validation",
                                )
                            }
                            Err(e) if e.is::<LeaseLost>() => return Err(e),
                            Err(_) => {
                                outcome = Outcome::failed(
                                    attempt,
                                    503,
                                    "Seasonal profile storage unavailable",
                                )
                            }
                        }
                    }
                    _ => outcome = Outcome::failed(attempt, 502, "Seasonal profile fetch failed"),
                }
                if attempt < settings.attempts {
                    next_fetch = next_fetch.max(
                        Instant::now()
                            + Duration::from_millis((1000u64 << (attempt - 1)).min(30_000)),
                    );
                }
            }
            if Instant::now() >= until && outcome.kind == "error" {
                summary.stop_reason = Some("max_run_ms");
                break 'work;
            }
            outcome
        };
        lease.save(aid, target, &result)?;
        match result.kind {
            "completed" => summary.completed += 1,
            "not_found" => summary.not_found += 1,
            "superseded" => summary.superseded += 1,
            _ => summary.errors += 1,
        }
        if result.inserted {
            summary.new_snapshots += 1;
        }
    }
    Ok(summary)
}
async fn work(path: &Path, players: &Path) -> Result<Summary> {
    let settings = Settings::load(path.to_owned(), players.to_owned())?;
    if settings.budget.is_zero() {
        return Ok(Summary {
            stop_reason: Some("max_run_ms"),
            ..Summary::default()
        });
    }
    let until = Instant::now() + settings.budget;
    let cycle = Cycle::settings(now_ms()).ok_or("Seasonal JSON feed unavailable")?;
    let source = Source::connect().ok_or("Seasonal public source unavailable")?;
    let lease = Lease::take(&settings, cycle.id())?;
    drain(&settings, &cycle, &lease, &source, until).await
}
pub(crate) fn run() -> i32 {
    let args = env::args_os().skip(2).collect::<Vec<_>>();
    let players = tracked_pve_http::configured_path(&["SQLITE_PATH"], "/data/players.db");
    let (path, players) = match args.as_slice() {
        [path] => (Path::new(path), players.as_path()),
        [path, players] => (Path::new(path), Path::new(players)),
        _ => {
            eprintln!("usage: tarkov-backend drain-seasonal-profile-queue PROGRESSION [PLAYERS]");
            return 2;
        }
    };
    let out = (|| -> Result<Summary> {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?
            .block_on(work(path, players))
    })();
    match out {
        Ok(summary) => {
            crate::log_json(&serde_json::to_value(summary).expect("seasonal queue summary"));
            0
        }
        Err(e) => {
            eprintln!("Seasonal queue failed: {e}");
            1
        }
    }
}
