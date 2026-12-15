use crate::{
    arena_feed::{self, SourceMode},
    arena_normalized_writer::LeaseLost,
    arena_queue::{self, Lease, Settings},
    arena_repair, arena_wire, now_ms,
};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde_json::{Value, json};
use std::{collections::BTreeMap, env, error::Error, path::Path};
use tokio::time::Instant;

type AnyResult<T> = Result<T, Box<dyn Error>>;
const DAY: i64 = 86_400_000;

fn index_poll_at(db: &Connection) -> rusqlite::Result<i64> {
    let has_meta: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='arena_player_index_meta')",
        [],
        |r| r.get(0),
    )?;
    if has_meta {
        let value = db
            .query_row(
                "SELECT value FROM arena_player_index_meta WHERE key='last_poll_at'",
                [],
                |r| r.get::<_, String>(0),
            )
            .optional()?
            .and_then(|s| s.parse::<i64>().ok())
            .unwrap_or_default();
        if value > 0 {
            return Ok(value);
        }
    }
    let has_synced_at: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('arena_player_index') WHERE name='synced_at')",
        [], |r| r.get(0),
    )?;
    if !has_synced_at {
        return Ok(0);
    }
    db.query_row(
        "SELECT COALESCE(MAX(synced_at),0) FROM arena_player_index WHERE mode='arena'",
        [],
        |r| r.get(0),
    )
}
fn finish(lease: &mut Lease, report: &mut Value) -> AnyResult<()> {
    let at = now_ms();
    let tx = lease
        .db
        .transaction_with_behavior(TransactionBehavior::Immediate)?;
    let valid: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM arena_profile_sync_lease WHERE id=1
             AND owner=?1 AND heartbeat_at BETWEEN ?2 AND ?3)",
        params![lease.owner, at - lease.age, at],
        |r| r.get(0),
    )?;
    if !valid {
        return Err(LeaseLost.into());
    }
    let mut stmt =
        tx.prepare("SELECT status,COUNT(*) FROM arena_profile_sync_queue GROUP BY status")?;
    let statuses = stmt
        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))?
        .collect::<rusqlite::Result<BTreeMap<_, _>>>()?;
    drop(stmt);
    let (total, current): (i64, i64) = tx.query_row(
        "SELECT COUNT(*),COUNT(p.aid)
         FROM arena_player_index i LEFT JOIN excluded_players e ON e.aid=i.aid
         LEFT JOIN (
             SELECT aid FROM arena_mode_stats GROUP BY aid HAVING COUNT(DISTINCT arena_mode)=6
             AND SUM(arena_mode='overall')=1 AND MIN(parser_version)>=?1
         ) p ON p.aid=i.aid
         WHERE i.mode='arena' AND e.aid IS NULL",
        [arena_wire::PARSER_VERSION],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let backlog =
        statuses.get("pending").copied().unwrap_or(0) + statuses.get("error").copied().unwrap_or(0);
    let unresolved = total - current;
    let percent = if unresolved == 0 {
        100.0
    } else {
        ((current as f64 / total as f64 * 1_000_000.0).round() / 10_000.0).min(99.9999)
    };
    report["statuses"] = json!(statuses);
    report["backlog"] = json!(backlog);
    report["indexMissing"] = json!(unresolved);
    report["indexCurrent"] = json!(current);
    report["coverageTotal"] = json!(total);
    report["covered"] = json!(current);
    report["unresolved"] = json!(unresolved);
    report["coveragePercent"] = json!(percent);
    let mut stmt = tx.prepare(
        "INSERT INTO arena_profile_sync_meta(key,value) VALUES(?1,?2)
         ON CONFLICT(key) DO UPDATE SET value=excluded.value",
    )?;
    for (key, field) in [
        ("last_backlog", "backlog"),
        ("last_new_profiles", "queuedNewProfiles"),
        ("last_updated_profiles", "queuedUpdatedProfiles"),
        ("last_errors", "errors"),
        ("last_stale", "stale"),
        ("last_duration_ms", "durationMs"),
    ] {
        stmt.execute(params![key, report[field].to_string()])?;
    }
    let mut stored = report.clone();
    stored["at"] = json!(at);
    stmt.execute(params!["last_summary", stored.to_string()])?;
    drop(stmt);
    tx.commit()?;
    Ok(())
}
fn stopped(stage: &str, reason: &str, migrations: Value) -> Value {
    json!({ "stage":stage,"stopped":true,"stopReason":reason,"migrations":migrations })
}
async fn collect(path: &Path, mode: SourceMode) -> AnyResult<Value> {
    let started = Instant::now();
    let epoch = now_ms();
    let config = Settings::load(path.to_owned())?;
    if config.budget.is_zero() {
        return Ok(stopped("start", "max_run_ms", json!({})));
    }
    let until = started + config.budget;
    arena_feed::init(path)?;
    let mut lease = Lease::take(&config)?;
    let migration = arena_repair::run_held(&mut lease, until.into_std())?;
    if migration["stopped"] == true {
        return Ok(stopped(
            "repair",
            migration["stopReason"]
                .as_str()
                .unwrap_or(if Instant::now() >= until {
                    "max_run_ms"
                } else {
                    "repair_incomplete"
                }),
            migration["migrations"].clone(),
        ));
    }
    let previous = index_poll_at(&lease.db)?;
    let Some(feed) = arena_feed::poll_held(&config, &mut lease, mode, epoch, until).await? else {
        return Ok(stopped(
            "feed",
            "max_run_ms",
            migration["migrations"].clone(),
        ));
    };
    let drain = arena_queue::drain_held(config, &mut lease, until).await?;
    let mut result = serde_json::to_value(feed)?;
    result.as_object_mut().expect("Arena feed object").append(
        serde_json::to_value(drain)?
            .as_object_mut()
            .expect("Arena drain object"),
    );
    result["migrations"] = migration["migrations"].clone();
    result["migration"] = result["migrations"]["v3"].clone();
    result["index"] =
        json!({"checked":false,"previousPollAt":previous,"refreshDue":previous <= epoch - DAY});
    result["stopped"] = json!(matches!(
        result["stopReason"].as_str(),
        Some("signal" | "max_run_ms" | "max_completed")
    ));
    result["durationMs"] = json!(started.elapsed().as_millis());
    finish(&mut lease, &mut result)?;
    Ok(result)
}
pub(crate) fn run() -> i32 {
    let args: Vec<_> = env::args_os().skip(2).collect();
    let (path, mode) = match args.as_slice() {
        [path] => (path, SourceMode::Public),
        [path, flag] if flag == "--index-only" => (path, SourceMode::IndexOnly),
        _ => {
            eprintln!("usage: tarkov-backend sync-arena-profiles PLAYERS [--index-only]");
            return 2;
        }
    };
    let result = (|| -> AnyResult<Value> {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()?
            .block_on(collect(Path::new(path), mode))
    })();
    match result {
        Ok(report) => {
            crate::log_json(&report);
            0
        }
        Err(error) => {
            eprintln!("Arena collector failed: {error}");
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
