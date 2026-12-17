use crate::{
    now_ms,
    pve_feed::{self, Lease},
    snapshot_normalization::Mode,
    tarkov_profile_parser::Level,
    tarkov_xp_reference,
    tracked_profile_sync::{self, CaptureStage, Job, Profile},
    tracked_pve_http::Source,
};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::Serialize;
use serde_json::Value;
use std::{borrow::Cow, collections::BTreeMap, env, error::Error, path::PathBuf, time::Duration};
use tokio::time::{self, Instant};
type AnyResult<T> = Result<T, Box<dyn Error>>;

const DAY: i64 = 86_400_000;
pub(crate) struct Settings {
    pub(crate) mode: Mode,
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
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    capture_failures: BTreeMap<CaptureStage, CaptureCounts>,
    superseded: usize,
    pub(crate) stop_reason: Option<&'static str>,
    pub(crate) duration_ms: u128,
}
#[derive(Default, Serialize)]
#[serde(rename_all = "camelCase")]
struct CaptureCounts {
    sqlite: BTreeMap<i32, usize>,
    without_code: usize,
    overflow: usize,
}
impl CaptureCounts {
    fn record(&mut self, code: Option<i32>) {
        // Bound last_summary even if SQLite returns unexpected extended codes.
        match code {
            None => self.without_code += 1,
            Some(code) if self.sqlite.len() < 8 || self.sqlite.contains_key(&code) => {
                *self.sqlite.entry(code).or_default() += 1;
            }
            Some(_) => self.overflow += 1,
        }
    }
}
#[derive(Clone, Copy)]
struct Work {
    aid: i64,
    version: i64,
}
struct Outcome {
    status: &'static str,
    http_status: u16,
    message: Option<Cow<'static, str>>,
    stale_version: Option<i64>,
    capture_failure: Option<(CaptureStage, Option<i32>)>,
}
impl Outcome {
    fn new(status: &'static str, http_status: u16, message: Option<&'static str>) -> Self {
        Self {
            status,
            http_status,
            message: message.map(Cow::Borrowed),
            stale_version: None,
            capture_failure: None,
        }
    }
    fn expired(target: i64, actual: i64) -> Self {
        Self {
            status: "error",
            http_status: 409,
            message: Some(Cow::Owned(format!(
                "upstream profile version {actual} is older than expired target {target}"
            ))),
            stale_version: Some(actual),
            capture_failure: None,
        }
    }
    fn error(message: &'static str) -> Self {
        Self::new("error", 503, Some(message))
    }
    fn capture_error(stage: CaptureStage, error: &(dyn Error + 'static)) -> Self {
        let code = match error.downcast_ref::<rusqlite::Error>() {
            Some(
                rusqlite::Error::SqliteFailure(e, _)
                | rusqlite::Error::SqlInputError { error: e, .. },
            ) => Some(e.extended_code),
            _ => None,
        };
        Self {
            capture_failure: Some((stage, code)),
            ..Self::error("public profile capture failed")
        }
    }
}
impl Summary {
    pub(crate) fn capture_failure_event(&self, mode: Mode) -> Option<Value> {
        if self.capture_failures.is_empty() {
            return None;
        }
        Some(serde_json::json!({
            "event": "persistent_profile_capture_failures",
            "mode": mode.as_str(),
            "captureFailures": self.capture_failures,
        }))
    }

    fn saved(&mut self, outcome: &Outcome) {
        match outcome.status {
            _ if outcome.stale_version.is_some() => self.stale += 1,
            "completed" => self.completed += 1,
            "not_found" => self.not_found += 1,
            "stale" => self.stale += 1,
            "skipped" => self.skipped += 1,
            _ => {
                self.errors += 1;
                if let Some((stage, code)) = outcome.capture_failure {
                    self.capture_failures.entry(stage).or_default().record(code);
                }
            }
        }
    }
}
enum Attempt {
    Finish(Outcome),
    Deferred(Outcome),
    Superseded,
}
pub(crate) fn numeric<T>(key: &str, fallback: T, min: T, max: T) -> AnyResult<T>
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
    pub(crate) fn for_mode(players: PathBuf, progression: PathBuf, mode: Mode) -> AnyResult<Self> {
        let (prefix, default, max) = match mode {
            Mode::Pve => ("PVE", 720_000u64, 780_000),
            Mode::Regular => ("REGULAR", 3_000_000u64, 86_400_000),
        };
        let key = |suffix| format!("{prefix}_PROFILE_SYNC_{suffix}");
        let max_run = numeric(&key("MAX_RUN_MS"), default, 60_000, max)?;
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
            mode,
            players,
            progression,
            attempts: numeric(&key("MAX_RETRIES"), 3usize, 0, 10)? + 1,
            request_timeout: Duration::from_millis(numeric(
                &key("TIMEOUT_MS"),
                30_000u64,
                1_000,
                300_000,
            )?),
            spacing: Duration::from_secs_f64(1.0 / numeric(&key("RPS"), 2.0f64, 0.1, 20.0)?),
            budget: Duration::from_millis(budget),
        })
    }
}
fn next(db: &Connection, run_id: &str, count: usize, mode: Mode) -> rusqlite::Result<Option<Work>> {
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
        let prefix = mode.as_str();
        let stale = if matches!(mode, Mode::Regular) {
            "AND q.stale_version IS NULL"
        } else {
            ""
        };
        let query = format!("SELECT q.aid,q.feed_updated_at FROM {prefix}_profile_sync_queue q
          INDEXED BY idx_{prefix}_profile_sync_queue_{index}
          WHERE q.status IN ('pending','error') AND COALESCE(q.last_run_id,'')<>?1 {stale}
          AND NOT EXISTS (SELECT 1 FROM excluded_players e WHERE e.aid=q.aid)
          AND NOT EXISTS (SELECT 1 FROM progression_sync.progression_snapshots s WHERE s.mode='{prefix}'
            AND s.cycle_id='persistent' AND s.aid=q.aid AND s.profile_updated_at>=q.feed_updated_at)
          {condition} ORDER BY {sort} LIMIT 1");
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
pub(crate) fn heartbeat_mode(db: &Connection, owner: &str, mode: Mode) -> AnyResult<()> {
    let prefix = mode.as_str();
    if db.execute(
        &format!("UPDATE {prefix}_profile_sync_lease SET heartbeat_at=?1 WHERE id=1 AND owner=?2"),
        params![now_ms(), owner],
    )? != 1
    {
        return Err(format!("{prefix} profile sync lease was lost").into());
    }
    Ok(())
}
fn still_current(lease: &Lease, work: Work, mode: Mode) -> rusqlite::Result<bool> {
    let prefix = mode.as_str();
    let stale = if matches!(mode, Mode::Regular) {
        "AND q.stale_version IS NULL"
    } else {
        ""
    };
    lease.db.query_row(
        &format!(
            "SELECT EXISTS(SELECT 1 FROM {prefix}_profile_sync_queue q
      WHERE q.aid=?1 AND q.feed_updated_at=?2 AND q.status IN ('pending','error') {stale}
      AND NOT EXISTS(SELECT 1 FROM excluded_players e WHERE e.aid=q.aid))"
        ),
        params![work.aid, work.version],
        |r| r.get(0),
    )
}
fn save(
    lease: &mut Lease,
    work: Work,
    attempts: usize,
    outcome: &Outcome,
    mode: Mode,
) -> AnyResult<bool> {
    let tx = lease
        .db
        .transaction_with_behavior(TransactionBehavior::Immediate)?;
    heartbeat_mode(&tx, &lease.owner, mode)?;
    let prefix = mode.as_str();
    let stale = if matches!(mode, Mode::Regular) {
        ",stale_version=?9"
    } else {
        ""
    };
    let active = if matches!(mode, Mode::Regular) {
        "AND stale_version IS NULL"
    } else {
        ""
    };
    let sql=format!("UPDATE {prefix}_profile_sync_queue SET status=?1,attempts=attempts+?2,
        http_status=?3,error=?4,last_run_id=?5,updated_at=?6 {stale}
        WHERE aid=?7 AND feed_updated_at=?8 AND status IN ('pending','error') {active}
          AND NOT EXISTS(SELECT 1 FROM excluded_players e WHERE e.aid={prefix}_profile_sync_queue.aid)");
    let now = now_ms();
    let attempts = attempts as i64;
    let message = outcome.message.as_deref();
    let args = params![
        outcome.status,
        attempts,
        outcome.http_status,
        message,
        lease.owner,
        now,
        work.aid,
        work.version
    ];
    let changed = match mode {
        Mode::Pve => tx.execute(&sql, args)?,
        Mode::Regular => {
            let mut args = args.to_vec();
            args.push(&outcome.stale_version);
            tx.execute(&sql, args.as_slice())?
        }
    };
    tx.commit()?;
    Ok(changed != 0)
}
fn latest_snapshot(db: &Connection, work: Work, mode: Mode) -> rusqlite::Result<bool> {
    db.query_row(
        "SELECT EXISTS(SELECT 1 FROM progression_sync.progression_snapshots s
        WHERE s.mode=?3 AND cycle_id='persistent' AND aid=?1 AND profile_updated_at>=?2)",
        params![work.aid, work.version, mode.as_str()],
        |r| r.get(0),
    )
}
fn version_conflict(mode: Mode, work: Work, cutoff: i64, value: &Value) -> Attempt {
    if matches!(mode, Mode::Pve) {
        return Attempt::Finish(Outcome::new("stale", 409, None));
    }
    if let Some(actual) = value.as_i64().filter(|n| *n > 0 && *n < work.version)
        && work.version < cutoff
    {
        return Attempt::Finish(Outcome::expired(work.version, actual));
    }
    Attempt::Deferred(Outcome::new(
        "error",
        409,
        Some("upstream profile version did not match"),
    ))
}
async fn attempt(
    config: &Settings,
    lease: &Lease,
    source: &Source,
    work: Work,
    until: Instant,
    regular_cutoff: i64,
    levels: &mut Option<Vec<Level>>,
) -> AnyResult<Attempt> {
    let remaining = until.saturating_duration_since(Instant::now());
    let fetched = time::timeout(
        remaining.min(config.request_timeout),
        tracked_profile_sync::fetch(&source.client, &source.url_mode(config.mode, work.aid)),
    )
    .await;
    let raw = match fetched {
        Ok(Ok(Profile::Found(profile))) => profile,
        Ok(Ok(Profile::Missing)) => {
            return Ok(Attempt::Finish(Outcome::new("not_found", 404, None)));
        }
        Ok(Err(_)) => {
            return Ok(Attempt::Deferred(Outcome::error(
                "public profile source failed",
            )));
        }
        Err(_) => {
            return Ok(Attempt::Deferred(Outcome::error(
                "public profile source timed out",
            )));
        }
    };
    if matches!(config.mode, Mode::Regular) && levels.is_none() {
        let remaining = until.saturating_duration_since(Instant::now());
        let reference = source.levels_url();
        let loaded = time::timeout(
            remaining.min(config.request_timeout),
            tarkov_xp_reference::load_at(&source.client, &reference),
        )
        .await;
        *levels = Some(match loaded {
            Ok(Ok(levels)) => levels,
            _ => tarkov_xp_reference::fallback().to_vec(),
        });
    }
    if Instant::now() >= until {
        return Ok(Attempt::Deferred(Outcome::error(
            "profile capture deadline elapsed",
        )));
    }
    heartbeat_mode(&lease.db, &lease.owner, config.mode)?;
    if !still_current(lease, work, config.mode)? {
        return Ok(Attempt::Superseded);
    }
    let job = Job {
        progression: config.progression.clone(),
        players: config.players.clone(),
        mode: config.mode,
        aid: work.aid,
        expected: work.version,
    };
    let table = levels
        .as_deref()
        .unwrap_or_else(|| tarkov_xp_reference::fallback());
    let value = match tracked_profile_sync::capture_raw(&job, &raw, table) {
        Ok(value) => value,
        Err((stage, error)) => {
            return Ok(Attempt::Deferred(Outcome::capture_error(
                stage,
                error.as_ref(),
            )));
        }
    };
    if let Some(actual) = value.get("actualUpdatedAt") {
        return Ok(version_conflict(config.mode, work, regular_cutoff, actual));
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
    } else if !latest_snapshot(&lease.db, work, config.mode)? {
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
    let prefix = config.mode.as_str();
    lease.db.execute_batch(&format!("
CREATE INDEX IF NOT EXISTS idx_{prefix}_profile_sync_queue_fresh ON {prefix}_profile_sync_queue(feed_updated_at DESC,aid) WHERE status='pending';
CREATE INDEX IF NOT EXISTS idx_{prefix}_profile_sync_queue_debt ON {prefix}_profile_sync_queue(updated_at,aid) WHERE status IN ('pending','error');"))?;
    let mut levels = None;
    let regular_cutoff = now_ms() - started.elapsed().as_millis() as i64 - DAY;
    let until = started + config.budget;
    let mut next_fetch = Instant::now();
    loop {
        if Instant::now() >= until {
            summary.stop_reason = Some("max_run_ms");
            break;
        }
        let Some(work) = next(&lease.db, &lease.owner, summary.attempted, config.mode)? else {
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
            heartbeat_mode(&lease.db, &lease.owner, config.mode)?;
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
                until,
                regular_cutoff,
                &mut levels,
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
            if !save(lease, work, retry, &outcome, config.mode)? {
                summary.superseded += 1;
            } else {
                summary.saved(&outcome);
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
    let mut lease = Lease::get_mode(
        pve_feed::connect_mode(&config.players, &config.progression, config.mode)?,
        now_ms(),
        config.mode,
    )?;
    let source = Source::connect().ok_or("public profile source unavailable")?;
    tokio::select! {
        biased;
        _ = stop() => summary.stop_reason = Some("signal"),
        result = drain(&config,&mut lease,&mut summary,started,&source) => result?,
    }
    summary.duration_ms = started.elapsed().as_millis();
    Ok(summary)
}
pub(crate) fn run() -> i32 {
    run_mode(Mode::Pve)
}
pub(crate) fn run_regular() -> i32 {
    run_mode(Mode::Regular)
}
fn run_mode(mode: Mode) -> i32 {
    let args: Vec<_> = env::args_os().skip(2).collect();
    let [players, progression] = args.as_slice() else {
        eprintln!(
            "usage: tarkov-backend drain-{}-profile-queue PLAYERS PROGRESSION",
            mode.as_str()
        );
        return 2;
    };
    let result = Settings::for_mode(players.into(), progression.into(), mode).and_then(|config| {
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
            eprintln!("{} profile queue failed: {error}", mode.as_str());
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

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn saved_capture_errors_only_report_stages_and_numeric_codes() {
        let mut summary = Summary::default();
        summary.saved(&Outcome::expired(20, 10));
        summary.saved(&Outcome::error("public profile source failed"));
        assert!(json!(summary).get("captureFailures").is_none());
        assert!(summary.capture_failure_event(Mode::Regular).is_none());
        assert!(summary.capture_failure_event(Mode::Pve).is_none());

        let sql = rusqlite::Error::SqliteFailure(
            rusqlite::ffi::Error::new(1811),
            Some("sensitive trigger detail".into()),
        );
        let failure = Outcome::capture_error(CaptureStage::Current, &sql);
        assert_eq!(failure.http_status, 503);
        assert_eq!(
            failure.message.as_deref(),
            Some("public profile capture failed")
        );
        summary.saved(&failure);
        summary.saved(&failure);
        summary.saved(&Outcome::capture_error(
            CaptureStage::Payload,
            &std::io::Error::other("private detail"),
        ));
        assert_eq!((summary.stale, summary.errors), (1, 4));
        assert_eq!(
            json!(summary)["captureFailures"],
            json!({
                "current":{"sqlite":{"1811":2},"withoutCode":0,"overflow":0},
                "payload":{"sqlite":{},"withoutCode":1,"overflow":0}
            })
        );
        for mode in [Mode::Regular, Mode::Pve] {
            assert_eq!(
                summary.capture_failure_event(mode),
                Some(json!({
                    "event":"persistent_profile_capture_failures",
                    "mode":mode.as_str(),
                    "captureFailures":json!(summary)["captureFailures"],
                }))
            );
        }
    }

    #[test]
    fn capture_codes_are_bounded_without_losing_counts() {
        let mut counts = CaptureCounts::default();
        for code in 1..=50 {
            counts.record(Some(code));
        }
        counts.record(Some(1));
        counts.record(None);
        assert_eq!(counts.sqlite.len(), 8);
        assert_eq!(counts.sqlite[&1], 2);
        assert_eq!((counts.overflow, counts.without_code), (42, 1));
    }
}
