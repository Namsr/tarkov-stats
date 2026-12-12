use crate::{
    now_ms,
    pve_feed::{self, Lease},
    snapshot_normalization::Mode,
    tracked_profile_sync::{self, Job, Profile},
    tracked_pve_http::Source,
};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::Serialize;
use serde_json::Value;
use std::{env, error::Error, path::PathBuf, time::Duration};
use tokio::time::{self, Instant};
type AnyResult<T> = Result<T, Box<dyn Error>>;

const DAY: i64 = 86_400_000;
const FILTER: &str = "
  WHERE q.status IN ('pending','error') AND COALESCE(q.last_run_id,'')<>?1
  AND NOT EXISTS (SELECT 1 FROM excluded_players e WHERE e.aid=q.aid)
  AND NOT EXISTS (SELECT 1 FROM progression_sync.progression_snapshots s WHERE s.mode='pve'
    AND s.cycle_id='persistent' AND s.aid=q.aid AND s.profile_updated_at>=q.feed_updated_at)";
const SCHEMA: &str = "
CREATE INDEX IF NOT EXISTS idx_pve_profile_sync_queue_fresh ON pve_profile_sync_queue(feed_updated_at DESC,aid) WHERE status='pending';
CREATE INDEX IF NOT EXISTS idx_pve_profile_sync_queue_debt ON pve_profile_sync_queue(updated_at,aid) WHERE status IN ('pending','error');";
pub(crate) struct Settings {
    pub(crate) players: PathBuf,
    pub(crate) progression: PathBuf,
    pub(crate) attempts: usize,
    pub(crate) request_timeout: Duration,
    spacing: Duration,
    pub(crate) budget: Duration,
}
#[derive(Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Summary {
    attempted: usize,
    completed: usize,
    not_found: usize,
    stale: usize,
    pub(crate) skipped: usize,
    errors: usize,
    superseded: usize,
    pub(crate) stop_reason: Option<&'static str>,
    pub(crate) duration_ms: u128,
}
#[derive(Clone, Copy)]
struct Work {
    aid: i64,
    version: i64,
}
struct Outcome {
    status: &'static str,
    http_status: u16,
    message: Option<&'static str>,
}
impl Outcome {
    fn new(status: &'static str, http_status: u16, message: Option<&'static str>) -> Self {
        Self {
            status,
            http_status,
            message,
        }
    }
    fn error(message: &'static str) -> Self {
        Self::new("error", 503, Some(message))
    }
}
enum Attempt {
    Finish(Outcome),
    Deferred(Outcome),
    Superseded,
}
fn numeric<T>(key: &str, fallback: T, min: T, max: T) -> AnyResult<T>
where
    T: std::str::FromStr + PartialOrd,
{
    let value = match env::var(key).ok().filter(|v| !v.is_empty()) {
        Some(text) => text.parse().map_err(|_| format!("invalid {key}"))?,
        None => fallback,
    };
    if value >= min && value <= max {
        Ok(value)
    } else {
        Err(format!("invalid {key}").into())
    }
}
impl Settings {
    pub(crate) fn parse(players: PathBuf, progression: PathBuf) -> AnyResult<Self> {
        let max_run = numeric("PVE_PROFILE_SYNC_MAX_RUN_MS", 720_000u64, 60_000, 780_000)?;
        let budget = match env::var("PROFILE_QUEUE_DEADLINE_MS")
            .ok()
            .filter(|v| !v.is_empty())
        {
            Some(raw) => {
                let deadline: i64 = raw
                    .parse()
                    .map_err(|_| "invalid PROFILE_QUEUE_DEADLINE_MS")?;
                if !(1..=9_007_199_254_740_991).contains(&deadline) {
                    return Err("invalid PROFILE_QUEUE_DEADLINE_MS".into());
                }
                max_run.min(deadline.saturating_sub(now_ms()).max(0) as u64)
            }
            None => max_run,
        };
        Ok(Self {
            players,
            progression,
            attempts: numeric("PVE_PROFILE_SYNC_MAX_RETRIES", 3usize, 0, 10)? + 1,
            request_timeout: Duration::from_millis(numeric(
                "PVE_PROFILE_SYNC_TIMEOUT_MS",
                30_000u64,
                1_000,
                300_000,
            )?),
            spacing: Duration::from_secs_f64(
                1.0 / numeric("PVE_PROFILE_SYNC_RPS", 2.0f64, 0.1, 20.0)?,
            ),
            budget: Duration::from_millis(budget),
        })
    }
}
fn next(db: &Connection, run_id: &str, count: usize) -> rusqlite::Result<Option<Work>> {
    const LANES: [(&str, &str, &str); 2] = [
        (
            "fresh",
            "AND q.status='pending' AND q.feed_updated_at>=?2",
            "q.feed_updated_at DESC,q.aid",
        ),
        (
            "debt",
            "AND NOT(q.status='pending' AND q.feed_updated_at>=?2)",
            "q.updated_at,q.aid",
        ),
    ];
    let order = if count % 5 == 4 { [1, 0] } else { [0, 1] };
    let cutoff = now_ms() - DAY;
    for lane in order {
        let (index, condition, sort) = LANES[lane];
        let query = format!("SELECT q.aid,q.feed_updated_at FROM pve_profile_sync_queue q
          INDEXED BY idx_pve_profile_sync_queue_{index} {FILTER} {condition} ORDER BY {sort} LIMIT 1");
        let row = db
            .prepare_cached(&query)?
            .query_row(params![run_id, cutoff], |r| {
                Ok(Work {
                    aid: r.get(0)?,
                    version: r.get(1)?,
                })
            })
            .optional()?;
        if row.is_some() {
            return Ok(row);
        }
    }
    Ok(None)
}
pub(crate) fn heartbeat(db: &Connection, owner: &str) -> AnyResult<()> {
    if db.execute(
        "UPDATE pve_profile_sync_lease SET heartbeat_at=?1 WHERE id=1 AND owner=?2",
        params![now_ms(), owner],
    )? != 1
    {
        return Err("PvE profile sync lease was lost".into());
    }
    Ok(())
}
fn still_current(lease: &Lease, work: Work) -> rusqlite::Result<bool> {
    lease.db.query_row("SELECT EXISTS(SELECT 1 FROM pve_profile_sync_queue q WHERE q.aid=?1 AND q.feed_updated_at=?2
      AND q.status IN ('pending','error') AND NOT EXISTS(SELECT 1 FROM excluded_players e WHERE e.aid=q.aid))",
      params![work.aid,work.version], |r| r.get(0))
}
fn save(lease: &mut Lease, work: Work, attempts: usize, outcome: Outcome) -> AnyResult<bool> {
    let tx = lease
        .db
        .transaction_with_behavior(TransactionBehavior::Immediate)?;
    heartbeat(&tx, &lease.owner)?;
    let changed = tx.execute(
        "UPDATE pve_profile_sync_queue SET status=?1,attempts=attempts+?2,
        http_status=?3,error=?4,last_run_id=?5,updated_at=?6
        WHERE aid=?7 AND feed_updated_at=?8 AND status IN ('pending','error')
          AND NOT EXISTS(SELECT 1 FROM excluded_players e WHERE e.aid=pve_profile_sync_queue.aid)",
        params![
            outcome.status,
            attempts as i64,
            outcome.http_status,
            outcome.message,
            lease.owner,
            now_ms(),
            work.aid,
            work.version
        ],
    )?;
    tx.commit()?;
    Ok(changed != 0)
}
fn latest_snapshot(db: &Connection, work: Work) -> rusqlite::Result<bool> {
    db.query_row(
        "SELECT EXISTS(SELECT 1 FROM progression_sync.progression_snapshots s
        WHERE s.mode='pve' AND cycle_id='persistent' AND aid=?1 AND profile_updated_at>=?2)",
        params![work.aid, work.version],
        |r| r.get(0),
    )
}
async fn attempt(
    config: &Settings,
    lease: &Lease,
    source: &Source,
    work: Work,
    timeout: Duration,
) -> AnyResult<Attempt> {
    let fetched = time::timeout(
        timeout,
        tracked_profile_sync::fetch(&source.client, &source.url(work.aid)),
    )
    .await;
    let raw = match fetched {
        Ok(Ok(Profile::Found(profile))) => profile,
        Ok(Ok(Profile::Missing)) => {
            return Ok(Attempt::Finish(Outcome::new("not_found", 404, None)));
        }
        Ok(Err(_)) => {
            return Ok(Attempt::Deferred(Outcome::error(
                "PvE profile source failed",
            )));
        }
        Err(_) => {
            return Ok(Attempt::Deferred(Outcome::error(
                "PvE profile source timed out",
            )));
        }
    };
    heartbeat(&lease.db, &lease.owner)?;
    if !still_current(lease, work)? {
        return Ok(Attempt::Superseded);
    }
    let job = Job {
        progression: config.progression.clone(),
        players: config.players.clone(),
        mode: Mode::Pve,
        aid: work.aid,
        expected: work.version,
    };
    let value = match tracked_profile_sync::sync_raw(&job, &raw) {
        Ok(value) => value,
        Err(_) => {
            return Ok(Attempt::Deferred(Outcome::error(
                "PvE profile capture failed",
            )));
        }
    };
    if value.get("actualUpdatedAt").is_some() {
        return Ok(Attempt::Finish(Outcome::new("stale", 409, None)));
    }
    let skipped = match value.get("state").and_then(Value::as_str) {
        Some("skipped_before_cutoff") => Some("skipped_before_cutoff"),
        Some("skipped_missing_skill_date") => Some("skipped_missing_skill_date"),
        _ => None,
    };
    let outcome = if skipped.is_some() {
        Attempt::Finish(Outcome::new("skipped", 200, skipped))
    } else if value
        .get("profileUpdatedAt")
        .and_then(Value::as_i64)
        .is_none_or(|v| v < work.version)
    {
        Attempt::Deferred(Outcome::error(
            "source profile did not reach the queued version",
        ))
    } else if !latest_snapshot(&lease.db, work)? {
        Attempt::Deferred(Outcome::error("capture did not store the queued version"))
    } else {
        Attempt::Finish(Outcome::new("completed", 200, None))
    };
    Ok(outcome)
}
pub(crate) async fn drain(
    config: &Settings,
    lease: &mut Lease,
    summary: &mut Summary,
    started: Instant,
    source: &Source,
) -> AnyResult<()> {
    lease.db.execute_batch(SCHEMA)?;
    let until = started + config.budget;
    let mut next_fetch = Instant::now();
    loop {
        if Instant::now() >= until {
            summary.stop_reason = Some("max_run_ms");
            break;
        }
        let Some(work) = next(&lease.db, &lease.owner, summary.attempted)? else {
            break;
        };
        summary.attempted += 1;
        for retry in 1..=config.attempts {
            if next_fetch >= until || Instant::now() >= until {
                summary.stop_reason = Some("max_run_ms");
                return Ok(());
            }
            time::sleep_until(next_fetch).await;
            let remaining = until.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                summary.stop_reason = Some("max_run_ms");
                return Ok(());
            }
            heartbeat(&lease.db, &lease.owner)?;
            let remaining = until.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                summary.stop_reason = Some("max_run_ms");
                return Ok(());
            }
            next_fetch = Instant::now() + config.spacing;
            let outcome = match attempt(
                config,
                lease,
                source,
                work,
                remaining.min(config.request_timeout),
            )
            .await?
            {
                Attempt::Finish(outcome) => outcome,
                Attempt::Superseded => {
                    summary.superseded += 1;
                    break;
                }
                Attempt::Deferred(outcome) => {
                    let now = Instant::now();
                    if now >= until {
                        summary.stop_reason = Some("max_run_ms");
                        return Ok(());
                    }
                    if retry < config.attempts {
                        let backoff = Duration::from_millis((1000u64 << (retry - 1)).min(30_000));
                        next_fetch = next_fetch.max(now + backoff);
                        continue;
                    }
                    outcome
                }
            };
            let status = outcome.status;
            if !save(lease, work, retry, outcome)? {
                summary.superseded += 1;
            } else {
                match status {
                    "completed" => summary.completed += 1,
                    "not_found" => summary.not_found += 1,
                    "stale" => summary.stale += 1,
                    "skipped" => summary.skipped += 1,
                    _ => summary.errors += 1,
                }
            }
            break;
        }
    }
    Ok(())
}
pub(crate) async fn stop() {
    #[cfg(unix)]
    if let Ok(mut term) = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
    {
        tokio::select! { _ = tokio::signal::ctrl_c() => {}, _ = term.recv() => {} }
        return;
    }
    let _ = tokio::signal::ctrl_c().await;
}
async fn run_job(config: Settings) -> AnyResult<Summary> {
    let started = Instant::now();
    let mut summary = Summary::default();
    if config.budget.is_zero() {
        summary.stop_reason = Some("max_run_ms");
        return Ok(summary);
    }
    let mut lease = Lease::get(
        pve_feed::connect(&config.players, &config.progression)?,
        now_ms(),
    )?;
    let source = Source::connect().ok_or("PvE profile source unavailable")?;
    tokio::select! {
        biased;
        _ = stop() => summary.stop_reason = Some("signal"),
        result = drain(&config,&mut lease,&mut summary,started,&source) => result?,
    }
    summary.duration_ms = started.elapsed().as_millis();
    Ok(summary)
}
pub(crate) fn run() -> i32 {
    let args: Vec<_> = env::args_os().skip(2).collect();
    let [players, progression] = args.as_slice() else {
        eprintln!("usage: tarkov-backend drain-pve-profile-queue PLAYERS PROGRESSION");
        return 2;
    };
    let result = Settings::parse(players.into(), progression.into()).and_then(|config| {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?
            .block_on(run_job(config))
    });
    match result {
        Ok(summary) => {
            crate::log_json(&serde_json::to_value(summary).expect("serializable queue summary"));
            0
        }
        Err(error) => {
            eprintln!("PvE profile queue failed: {error}");
            if error
                .downcast_ref::<rusqlite::Error>()
                .and_then(rusqlite::Error::sqlite_error_code)
                .is_some_and(|c| {
                    matches!(
                        c,
                        rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked
                    )
                })
            {
                75
            } else {
                1
            }
        }
    }
}
