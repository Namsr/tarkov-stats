use crate::{
    now_ms,
    pve_feed::{self, Counts, Lease},
    pve_queue::{self, Settings, Summary},
    pve_seed,
    snapshot_normalization::Mode,
    tracked_pve_http::Source,
};
use rusqlite::TransactionBehavior;
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    env,
    error::Error,
    io::{self, Write},
    time::Duration,
};
use tokio::time::{self, Instant};
type AnyResult<T> = Result<T, Box<dyn Error>>;

async fn feed(
    config: &Settings,
    lease: &mut Lease,
    source: &Source,
    sequence: Instant,
    started_at: i64,
) -> AnyResult<Option<Counts>> {
    let deadline = sequence + config.budget;
    let endpoint = source.feed_url(config.mode);
    for attempt in 1..=config.attempts {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Ok(None);
        }
        pve_queue::heartbeat_mode(&lease.db, &lease.owner, config.mode)?;
        let result = time::timeout(
            remaining.min(config.request_timeout),
            pve_feed::poll(lease, &source.client, &endpoint, started_at),
        )
        .await;
        let error = match result {
            Ok(Ok(counts)) => return Ok(Some(counts)),
            Ok(Err(error)) => error,
            Err(_) => Box::from("PvE feed timed out"),
        };
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Ok(None);
        }
        if attempt == config.attempts || !pve_feed::retryable(error.as_ref()) {
            return Err(error);
        }
        let wait = Duration::from_millis((1000u64 << (attempt - 1)).min(30_000));
        if wait >= remaining {
            return Ok(None);
        }
        time::sleep(wait).await;
    }
    unreachable!("attempt counts at least one");
}
fn snapshot_report(
    lease: &mut Lease,
    counts: Counts,
    mut outcomes: Summary,
    seeded: Option<pve_seed::Summary>,
    started: Instant,
    mode: Mode,
) -> AnyResult<Value> {
    let tx = lease
        .db
        .transaction_with_behavior(TransactionBehavior::Immediate)?;
    pve_queue::heartbeat_mode(&tx, &lease.owner, mode)?;
    let name = mode.as_str();
    let mut by_status = tx.prepare(&format!(
        "SELECT status,COUNT(*) FROM {name}_profile_sync_queue GROUP BY status"
    ))?;
    let statuses = by_status
        .query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
        })?
        .collect::<rusqlite::Result<BTreeMap<_, _>>>()?;
    drop(by_status);
    let (table, filter) = match mode {
        Mode::Pve => ("mode_players", "p.mode='pve' AND"),
        Mode::Regular => ("players", ""),
    };
    let (total,missing,current):(i64,i64,i64)=tx.query_row(&format!("WITH latest AS (
      SELECT aid,MAX(profile_updated_at) AS snapshot FROM progression_sync.progression_snapshots
      WHERE mode='{name}' AND cycle_id='persistent' GROUP BY aid
    ), targets AS (
      SELECT latest.snapshot,MAX(COALESCE(p.profile_updated_at,0),COALESCE(q.feed_updated_at,0)) AS target
      FROM {table} p LEFT JOIN latest ON latest.aid=p.aid LEFT JOIN {name}_profile_sync_queue q ON q.aid=p.aid
      WHERE {filter} NOT EXISTS(SELECT 1 FROM excluded_players e WHERE e.aid=p.aid)
    )
    SELECT COUNT(*),COALESCE(SUM(snapshot IS NULL),0),COALESCE(SUM(snapshot IS NOT NULL AND snapshot>=target),0)
    FROM targets"),[],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?)))?;
    let deferred: Option<i64> = match mode {
        Mode::Pve => None,
        Mode::Regular => Some(tx.query_row(
            "SELECT COUNT(*) FROM regular_profile_sync_queue WHERE stale_version IS NOT NULL",
            [],
            |r| r.get(0),
        )?),
    };
    let at = now_ms();
    let unresolved = total - current;
    let coverage = if total == 0 || current == total {
        100.0
    } else {
        ((current as f64 / total as f64 * 1_000_000.0).round() / 10_000.0).min(99.9999)
    };
    let stopped = outcomes.stop_reason.is_some();
    outcomes.duration_ms = started.elapsed().as_millis();
    let bootstrapping = counts.previous_watermark.is_none();
    let mut result = json!({
        "at":at,"bootstrapping":bootstrapping,"stopped":stopped,
        "snapshotMissing":missing,"snapshotLagging":unresolved-missing,"snapshotCurrent":current,
        "coverageTotal":total,"covered":current,"unresolved":unresolved,"coveragePercent":coverage,
        "backlog":statuses.get("pending").copied().unwrap_or(0)+statuses.get("error").copied().unwrap_or(0)-deferred.unwrap_or(0),
        "statuses":statuses,
    });
    let fields = result.as_object_mut().expect("summary is an object");
    match mode {
        Mode::Pve => {
            fields.insert("captureSkipped".into(), json!(outcomes.skipped));
        }
        Mode::Regular => {
            let nonexcluded = counts
                .tracked_in_feed
                .saturating_sub(counts.tracked_excluded.unwrap_or(0));
            let missing = (!counts.feed_not_modified).then(|| (total - nonexcluded as i64).max(0));
            fields.insert("missingFromFeed".into(), json!(missing));
            fields.insert("deferred".into(), json!(deferred));
        }
    }
    fields.extend(
        json!(counts)
            .as_object()
            .expect("feed counters are an object")
            .clone(),
    );
    fields.extend(
        json!(outcomes)
            .as_object()
            .expect("queue counters are an object")
            .clone(),
    );
    if let Some(seeded) = seeded {
        fields.extend(
            json!(seeded)
                .as_object()
                .expect("seed counters are an object")
                .clone(),
        );
    } else {
        fields.remove("skipped");
    }
    for (field, key) in [
        ("last_poll_at", "polledAt"),
        ("last_feed_max_updated_at", "maxFeedUpdatedAt"),
        ("last_feed_http_status", "feedHttpStatus"),
        ("last_backlog", "backlog"),
        ("last_new_profiles", "queuedNewProfiles"),
        ("last_updated_profiles", "queuedUpdatedProfiles"),
        ("last_errors", "errors"),
        ("last_duration_ms", "durationMs"),
    ] {
        pve_feed::set_mode_meta(&tx, field, &result[key].to_string(), mode)?;
    }
    if matches!(mode, Mode::Pve) {
        for (field, key) in [
            ("last_stale", "stale"),
            ("last_skipped", "skipped"),
            ("last_seeded_baselines", "inserted"),
        ] {
            pve_feed::set_mode_meta(&tx, field, &result[key].to_string(), mode)?;
        }
    }
    pve_feed::set_mode_meta(&tx, "last_summary", &result.to_string(), mode)?;
    tx.commit()?;
    // The nightly runner consumes stdout; stderr preserves counts across rounds.
    if let Some(event) = outcomes.capture_failure_event(mode) {
        let _ = writeln!(io::stderr().lock(), "{event}");
    }
    Ok(result)
}
async fn run_job(config: Settings) -> AnyResult<Value> {
    let started = Instant::now();
    if config.budget.is_zero() {
        return Ok(json!({"stopped":true,"stopReason":"max_run_ms"}));
    }
    let started_at = now_ms();
    let mode = config.mode;
    let mut lease = Lease::get_mode(
        pve_feed::connect_mode(&config.players, &config.progression, mode)?,
        started_at,
        mode,
    )?;
    let source = Source::connect().ok_or("public profile source unavailable")?;
    let seeded = if matches!(mode, Mode::Pve) {
        let watermark = pve_feed::read_mode_meta(&lease.db, "feed_watermark", mode)?
            .and_then(|value| value.parse::<i64>().ok())
            .filter(|n| *n > 0);
        Some(if watermark.is_none() {
            pve_seed::seed(&config.players, &config.progression)?
        } else {
            pve_seed::Summary::default()
        })
    } else {
        None
    };
    let outcome = tokio::select! {
        biased;
        _ = pve_queue::stop() => return Ok(json!({"stopped":true,"stopReason":"signal"})),
        result = feed(&config,&mut lease,&source,started,started_at) => result?,
    };
    let Some(counts) = outcome else {
        return Ok(json!({"stopped":true,"stopReason":"max_run_ms"}));
    };
    let mut summary = Summary::default();
    tokio::select! {
        biased;
        _ = pve_queue::stop() => summary.stop_reason = Some("signal"),
        result = pve_queue::drain(&config,&mut lease,&mut summary,started,&source) => result?,
    }
    snapshot_report(&mut lease, counts, summary, seeded, started, mode)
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
            "usage: tarkov-backend sync-{}-profiles PLAYERS PROGRESSION",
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
            crate::log_json(&summary);
            0
        }
        Err(error) => {
            eprintln!("{} profile collector failed: {error}", mode.feed_label());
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
