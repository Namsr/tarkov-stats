//! Rebuild dirty persistent identities using their revisions; one player per transaction.
use crate::snapshot_normalization::{self, Mode, NORMALIZATION_VERSION};
use rusqlite::{Connection, OpenFlags, TransactionBehavior, params};
use serde_json::{Value, json};
use std::{path::Path, time::Duration};

const MAX_LIMIT: usize = 100_000;
const PAGE: usize = 128;
const DEFAULT_LIMIT: usize = 10_000;
const FROM:&str="FROM progression_snapshots s
 LEFT JOIN progression_normalizations n ON n.mode=s.mode AND n.cycle_id=s.cycle_id AND n.aid=s.aid
 LEFT JOIN progression_personal_revisions r ON r.mode=s.mode AND r.cycle_id=s.cycle_id AND r.aid=s.aid
 WHERE s.mode=?1 AND s.cycle_id='persistent' AND s.aid>0
   AND (n.aid IS NULL OR n.version!=?2 OR n.revision!=COALESCE(r.revision,0))";
type Failure = Box<dyn std::error::Error>;

pub(crate) fn normalize_pending(path: &Path, mode: Mode, limit: usize) -> Result<Value, Failure> {
    if !path.is_file() {
        return Err("normalization requires an existing progression SQLite database".into());
    }
    let mut db = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    db.busy_timeout(Duration::from_secs(5))?;
    let mode_name = mode.as_str();
    let page = format!("SELECT DISTINCT s.aid {FROM} AND s.aid>?3 ORDER BY s.aid LIMIT ?4");
    let still_pending = format!("SELECT EXISTS(SELECT 1 {FROM} AND s.aid=?3)");
    let remains = format!("SELECT EXISTS(SELECT 1 {FROM})");
    let mut cursor = 0;
    let (mut attempted, mut normalized) = (0, 0);
    while attempted < limit {
        let selected = {
            let mut query = db.prepare_cached(&page)?;
            query
                .query_map(
                    params![
                        mode_name,
                        NORMALIZATION_VERSION,
                        cursor,
                        (limit - attempted).min(PAGE) as i64
                    ],
                    |r| r.get::<_, i64>(0),
                )?
                .collect::<rusqlite::Result<Vec<_>>>()?
        };
        if selected.is_empty() {
            break;
        }
        for aid in selected {
            cursor = aid;
            attempted += 1;
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let due = tx.query_row(
                &still_pending,
                params![mode_name, NORMALIZATION_VERSION, aid],
                |r| r.get::<_, bool>(0),
            )?;
            if !due {
                continue;
            }
            snapshot_normalization::normalize_one(&tx, mode, aid)?;
            tx.commit()?;
            normalized += 1;
        }
    }
    let remaining = db.query_row(&remains, params![mode_name, NORMALIZATION_VERSION], |r| {
        r.get::<_, bool>(0)
    })?;
    Ok(
        json!({"mode":mode_name,"attempted":attempted,"normalized":normalized,"remaining":remaining}),
    )
}
pub(crate) fn run() -> i32 {
    let mut args = std::env::args_os().skip(2);
    let path = args.next();
    let mode = args.next().and_then(|v| Mode::parse(v.to_str()?));
    let raw = args.next();
    let limit = raw
        .as_ref()
        .and_then(|v| v.to_str())
        .and_then(|s| s.parse::<usize>().ok())
        .filter(|n| (1..=MAX_LIMIT).contains(n));
    let (Some(path), Some(mode), None) = (path, mode, args.next()) else {
        eprintln!("normalize-pending-progression EXISTING_SQLITE MODE [LIMIT]");
        return 2;
    };
    if raw.is_some() && limit.is_none() {
        eprintln!("invalid pending normalization limit");
        return 2;
    }
    match normalize_pending(Path::new(&path), mode, limit.unwrap_or(DEFAULT_LIMIT)) {
        Ok(v) => {
            println!("{v}");
            0
        }
        Err(e) => {
            eprintln!("pending progression normalization stopped: {e}");
            if e.downcast_ref::<rusqlite::Error>()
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
