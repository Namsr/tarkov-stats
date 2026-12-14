use crate::{
    now_ms,
    pve_queue::stop,
    seasonal_feed,
    seasonal_operator::Cycle,
    seasonal_queue::{self, Lease, Settings},
    tracked_pve_http::{self, Source},
};
use rusqlite::OptionalExtension;
use serde_json::{Value, json};
use std::{collections::BTreeMap, env, error::Error, path::Path};
use tokio::time::Instant;

type Result<T> = std::result::Result<T, Box<dyn Error>>;
fn finish(lease: &mut Lease, report: &mut Value, started: Instant) -> Result<()> {
    let cycle = lease.cycle.clone();
    let tx = lease.transaction()?;
    let mut counts = tx.prepare(
        "SELECT status,COUNT(*) FROM seasonal_profile_sync_queue WHERE cycle_id=?1 GROUP BY status",
    )?;
    let statuses = counts
        .query_map([&cycle], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))
        })?
        .collect::<rusqlite::Result<BTreeMap<_, _>>>()?;
    drop(counts);
    let backlog =
        statuses.get("pending").copied().unwrap_or(0) + statuses.get("error").copied().unwrap_or(0);
    let (total, missing, lagging, current, freshness) = tx.query_row(
        "WITH latest AS (
             SELECT aid,MAX(profile_updated_at) AS updated_at FROM progression_snapshots
             WHERE mode='seasonal' AND cycle_id=?1 GROUP BY aid
         ) SELECT COUNT(*),COUNT(*) FILTER(WHERE latest.updated_at IS NULL),
           COUNT(*) FILTER(WHERE latest.updated_at<p.profile_updated_at),
           COUNT(*) FILTER(WHERE latest.updated_at>=p.profile_updated_at),MAX(latest.updated_at)
         FROM player_profiles p LEFT JOIN latest ON latest.aid=p.aid
         WHERE p.mode='seasonal' AND p.cycle_id=?1 AND p.confirmed_banned=0",
        [&cycle],
        |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, i64>(2)?,
                r.get::<_, i64>(3)?,
                r.get::<_, Option<i64>>(4)?,
            ))
        },
    )?;
    let percent = if total == 0 {
        100.0
    } else {
        ((current as f64 / total as f64) * 1_000_000.0).round() / 10_000.0
    };
    let marker = tx
        .query_row(
            "SELECT generation,materialized_at FROM progression_materializations
       WHERE mode='seasonal' AND cycle_id=?1",
            [&cycle],
            |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)),
        )
        .optional()?;
    let cohort_index: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema
         WHERE type='index' AND name='idx_player_profiles_seasonal_metrics')",
        [],
        |r| r.get(0),
    )?;
    let mut metadata = json!({"cycleId":cycle,"statuses":statuses,"backlog":backlog,
        "total":total,"missing":missing,"lagging":lagging,"current":current,"coveragePercent":percent,"freshnessAt":freshness,
        "materializationGeneration":marker.map(|(num,_)|num),"materializedAt":marker.map(|(_,at)|at),
        "cohortIndexReady":cohort_index,"durationMs":started.elapsed().as_millis()});
    report
        .as_object_mut()
        .expect("collector summary object")
        .append(metadata.as_object_mut().expect("collector metadata"));
    for (key, field) in [
        ("last_index_entries", "indexEntries"),
        ("last_indexed_missing_queued", "indexedMissingQueued"),
        ("last_backlog", "backlog"),
        ("last_completed", "completed"),
        ("last_not_found", "notFound"),
        ("last_superseded", "superseded"),
        ("last_errors", "errors"),
        ("last_new_snapshots", "newSnapshots"),
        ("last_duration_ms", "durationMs"),
        ("last_materialized_at", "materializedAt"),
        (
            "last_materialization_generation",
            "materializationGeneration",
        ),
        ("coverage_total", "total"),
        ("coverage_missing", "missing"),
        ("coverage_lagging", "lagging"),
        ("coverage_current", "current"),
        ("coverage_freshness_at", "freshnessAt"),
    ] {
        let value = &report[field];
        let text = if value.is_null() {
            String::new()
        } else {
            value.to_string()
        };
        seasonal_feed::set(&tx, &cycle, key, &text)?;
    }
    let mut summary = report.clone();
    summary["at"] = json!(now_ms());
    seasonal_feed::set(&tx, &cycle, "last_summary", &summary.to_string())?;
    tx.commit()?;
    Ok(())
}
async fn run_job(path: &Path, players: &Path) -> Result<Value> {
    let started = Instant::now();
    let epoch = now_ms();
    let settings = Settings::load(path.to_owned(), players.to_owned())?;
    let cutoff = || json!({"stopped":true,"stopReason":"max_run_ms","phase":"feed"});
    if settings.budget.is_zero() {
        return Ok(cutoff());
    }
    let until = started + settings.budget;
    let cycle = Cycle::settings(epoch).ok_or("Seasonal JSON feed unavailable")?;
    let source = Source::connect().ok_or("Seasonal public source unavailable")?;
    let mut lease = Lease::take(&settings, cycle.id())?;
    let feed = tokio::select! {
        biased;
        _=stop()=>return Ok(json!({"stopped":true,"stopReason":"signal","phase":"feed"})),
        result=seasonal_feed::poll(&settings,&cycle,&mut lease,epoch,until)=>result?,
    };
    let Some(feed) = feed else {
        return Ok(cutoff());
    };
    let queue = seasonal_queue::drain(&settings, &cycle, &lease, &source, until).await?;
    let mut report = serde_json::to_value(feed)?;
    report.as_object_mut().expect("feed object").append(
        serde_json::to_value(queue)?
            .as_object_mut()
            .expect("queue object"),
    );
    let exhausted = report["stopReason"] == "queue_exhausted";
    report["stopped"] = json!(!exhausted && report["stopReason"].is_string());
    if exhausted {
        report["stopReason"] = Value::Null;
    }
    finish(&mut lease, &mut report, started)?;
    Ok(report)
}
pub(crate) fn run() -> i32 {
    let args = env::args_os().skip(2).collect::<Vec<_>>();
    let defaults = tracked_pve_http::configured_path(&["SQLITE_PATH"], "/data/players.db");
    let (path, players) = match args.as_slice() {
        [path] => (Path::new(path), defaults.as_path()),
        [path, players] => (Path::new(path), Path::new(players)),
        _ => {
            eprintln!("usage: tarkov-backend sync-seasonal-profiles PROGRESSION [PLAYERS]");
            return 2;
        }
    };
    let result = (|| -> Result<Value> {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?
            .block_on(run_job(path, players))
    })();
    match result {
        Ok(report) => {
            crate::log_json(&report);
            0
        }
        Err(e) => {
            eprintln!("Seasonal profile collector failed: {e}");
            1
        }
    }
}
