//! Keep the previous raw analytics retention without owning browser telemetry or archives.
use chrono::{DateTime, Utc};
use rusqlite::{Connection, OpenFlags, OptionalExtension, TransactionBehavior, params};
use serde_json::{Value, json};
use std::{env, path::Path, time::Duration};
type Failure = Box<dyn std::error::Error>;

const DAY: i64 = 86_400_000;
const MIN_INTERVAL: i64 = 3_600_000;
const CHUNK: i64 = 5_000;
const REQUIRED: [&str; 4] = [
    "analytics_meta",
    "request_events",
    "page_views",
    "auth_activity_daily",
];

struct Cutoff {
    timestamp: i64,
    day: String,
}
impl Cutoff {
    fn at(now: i64) -> Result<Self, Failure> {
        let timestamp = now
            .checked_sub(90 * DAY)
            .ok_or("invalid analytics retention clock")?;
        let day = DateTime::<Utc>::from_timestamp_millis(timestamp)
            .ok_or("invalid analytics retention date")?
            .format("%Y-%m-%d")
            .to_string();
        Ok(Self { timestamp, day })
    }
}
fn check_tables(db: &Connection) -> Result<(), Failure> {
    let mut table =
        db.prepare("SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name=?1)")?;
    for name in REQUIRED {
        if !table.query_row([name], |row| row.get::<_, bool>(0))? {
            return Err("analytics retention requires an already initialized schema".into());
        }
    }
    Ok(())
}
fn last_cleanup(db: &Connection) -> rusqlite::Result<Option<i64>> {
    db.query_row(
        "SELECT value FROM analytics_meta WHERE key='last_cleanup_at'",
        [],
        |row| row.get::<_, String>(0),
    )
    .optional()
    .map(|value| value.and_then(|v| v.parse().ok()).filter(|v| *v >= 0))
}
fn pending(db: &Connection, c: &Cutoff) -> rusqlite::Result<bool> {
    db.query_row(
        "SELECT EXISTS(SELECT 1 FROM request_events WHERE occurred_at<?1)
        OR EXISTS(SELECT 1 FROM page_views WHERE occurred_at<?1)
        OR EXISTS(SELECT 1 FROM auth_activity_daily WHERE day<?2)",
        params![c.timestamp, c.day],
        |row| row.get(0),
    )
}
fn pass(path: &Path, now: i64, apply: bool) -> Result<Value, Failure> {
    if !path.is_file() {
        return Err("analytics retention requires an existing SQLite file".into());
    }
    let mut db = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_NO_MUTEX
            | if apply {
                OpenFlags::SQLITE_OPEN_READ_WRITE
            } else {
                OpenFlags::SQLITE_OPEN_READ_ONLY
            },
    )?;
    db.busy_timeout(Duration::from_millis(250))?;
    let cutoff = Cutoff::at(now)?;
    let tx = db.transaction_with_behavior(if apply {
        TransactionBehavior::Immediate
    } else {
        TransactionBehavior::Deferred
    })?;
    check_tables(&tx)?;
    let last = last_cleanup(&tx)?;
    let due = last.is_none_or(|last| now.saturating_sub(last) >= MIN_INTERVAL);
    if !apply || !due {
        let pending = pending(&tx, &cutoff)?;
        return Ok(json!({"applied":false,"due":due,"pending":pending,"lastCleanupAt":last}));
    }

    let requests=tx.execute("DELETE FROM request_events WHERE rowid IN
        (SELECT rowid FROM request_events WHERE occurred_at<?1 ORDER BY occurred_at,rowid LIMIT ?2)",
        params![cutoff.timestamp,CHUNK])?;
    let pageviews = tx.execute(
        "DELETE FROM page_views WHERE rowid IN
        (SELECT rowid FROM page_views WHERE occurred_at<?1 ORDER BY occurred_at,rowid LIMIT ?2)",
        params![cutoff.timestamp, CHUNK],
    )?;
    let activity = tx.execute(
        "DELETE FROM auth_activity_daily WHERE rowid IN
        (SELECT rowid FROM auth_activity_daily WHERE day<?1 ORDER BY day,rowid LIMIT ?2)",
        params![cutoff.day, CHUNK],
    )?;
    let more = pending(&tx, &cutoff)?;
    if !more {
        tx.execute(
            "INSERT INTO analytics_meta(key,value) VALUES ('last_cleanup_at',?1)
          ON CONFLICT(key) DO UPDATE SET value=excluded.value",
            [now.to_string()],
        )?;
    }
    tx.commit()?;
    Ok(
        json!({"applied":true,"due":true,"pending":more,"lastCleanupAt":if more{last}else{Some(now)},
        "pruned":{"requestEvents":requests,"pageViews":pageviews,"authActivity":activity}}),
    )
}
pub(crate) fn run() -> i32 {
    let args: Vec<_> = env::args_os().skip(2).collect();
    let [path, action] = args.as_slice() else {
        eprintln!(
            "usage: tarkov-backend maintain-analytics-retention EXISTING_ANALYTICS_SQLITE --check|--apply"
        );
        return 2;
    };
    let apply = match action.to_str() {
        Some("--check") => false,
        Some("--apply") => true,
        _ => {
            eprintln!("choose --check or --apply");
            return 2;
        }
    };
    match pass(Path::new(path), crate::now_ms(), apply) {
        Ok(report) => {
            crate::log_json(&report);
            0
        }
        Err(error) => {
            eprintln!("native analytics retention did not complete");
            if error
                .downcast_ref::<rusqlite::Error>()
                .and_then(rusqlite::Error::sqlite_error_code)
                .is_some_and(|code| {
                    matches!(
                        code,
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
