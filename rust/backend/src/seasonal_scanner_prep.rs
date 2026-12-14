use crate::{config, now_ms, seasonal_lifecycle};
use chrono::{DateTime, FixedOffset, Utc};
use rusqlite::{Connection, OpenFlags, OptionalExtension, TransactionBehavior, params};
use serde_json::{Value, json};
use std::{env, error::Error, path::Path, time::Duration};

type Result<T> = std::result::Result<T, Box<dyn Error>>;
const PAGE: i64 = 250;
const MIN_NEW: i64 = 100;
pub(crate) fn enqueue(
    db: &Connection,
    cycle: &str,
    aid: i64,
    kind: &str,
    priority: i64,
    previous: Option<i64>,
    at: i64,
) -> rusqlite::Result<()> {
    db.execute("INSERT INTO scan_tasks(mode,cycle_id,aid,kind,priority,state,previous_profile_updated_at,
        available_at,created_at,updated_at) VALUES('seasonal',?1,?2,?3,?4,'queued',?5,?6,?6,?6)
        ON CONFLICT(mode,cycle_id,aid,kind) DO UPDATE SET
        priority=MIN(scan_tasks.priority,excluded.priority),
        previous_profile_updated_at=COALESCE(excluded.previous_profile_updated_at,scan_tasks.previous_profile_updated_at),
        available_at=MIN(scan_tasks.available_at,excluded.available_at),
        state=CASE WHEN scan_tasks.state IN ('queued','leased') THEN scan_tasks.state ELSE 'queued' END,
        lease_owner=CASE WHEN scan_tasks.state='leased' THEN scan_tasks.lease_owner END,
        leased_until=CASE WHEN scan_tasks.state='leased' THEN scan_tasks.leased_until END,
        updated_at=excluded.updated_at",
        params![cycle,aid,kind,priority,previous,at])?;
    Ok(())
}
fn task_kind(hours: Option<f64>) -> &'static str {
    if hours.is_some() {
        "profile"
    } else {
        "linked_pvp"
    }
}
fn day_queue(db: &mut Connection, cycle: &str, at: i64) -> Result<bool> {
    let day = DateTime::<Utc>::from_timestamp_millis(at)
        .ok_or("invalid Seasonal scan date")?
        .with_timezone(&FixedOffset::east_opt(3 * 3600).expect("current Moscow offset"))
        .format("%Y-%m-%d")
        .to_string();
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let start: i64 = tx.query_row(
        "SELECT starts_at FROM season_cycles WHERE mode='seasonal' AND cycle_id=?1",
        [cycle],
        |r| r.get(0),
    )?;
    let inserted = tx.execute(
        "INSERT OR IGNORE INTO scan_daily_requeues(mode,cycle_id,local_date,created_at)
        VALUES('seasonal',?1,?2,?3)",
        params![cycle, day, at],
    )? == 1;
    if !inserted {
        return Ok(false);
    }
    let mut stmt = tx.prepare(
        "SELECT p.aid,p.profile_updated_at,p.snapshot_count,p.lifetime_pvp_hours,
        m.aid IS NOT NULL FROM player_profiles p LEFT JOIN scan_members m
        ON m.mode=p.mode AND m.cycle_id=p.cycle_id AND m.aid=p.aid AND m.active=1
        LEFT JOIN progression_snapshots s ON s.mode=p.mode AND s.cycle_id=p.cycle_id
        AND s.aid=p.aid AND s.profile_updated_at=p.profile_updated_at
        WHERE p.mode='seasonal' AND p.cycle_id=?1 AND p.confirmed_banned=0 AND
        (s.local_date IS NULL OR s.local_date<?2)",
    )?;
    for row in stmt.query_map(params![cycle, day], |r| {
        Ok((
            r.get::<_, i64>(0)?,
            r.get::<_, i64>(1)?,
            r.get::<_, i64>(2)?,
            r.get::<_, Option<f64>>(3)?,
            r.get::<_, bool>(4)?,
        ))
    })? {
        let (aid, updated, points, hours, on_panel) = row?;
        let priority = if on_panel {
            1
        } else if points >= 2 {
            2
        } else {
            3
        };
        enqueue(
            &tx,
            cycle,
            aid,
            task_kind(hours),
            priority,
            hours.map(|_| updated),
            at,
        )?;
    }
    drop(stmt);
    let mut stmt = tx.prepare(
        "SELECT c.aid,c.lifetime_pvp_hours FROM scan_candidates c LEFT JOIN player_profiles p
        ON p.mode=c.mode AND p.cycle_id=c.cycle_id AND p.aid=c.aid
        WHERE c.mode='seasonal' AND c.cycle_id=?1 AND p.aid IS NULL",
    )?;
    for row in stmt.query_map([cycle], |r| {
        Ok((r.get::<_, i64>(0)?, r.get::<_, Option<f64>>(1)?))
    })? {
        let (aid, hours) = row?;
        enqueue(&tx, cycle, aid, task_kind(hours), 4, None, at)?;
    }
    drop(stmt);
    seasonal_lifecycle::panel(&tx, cycle, start, at)?;
    tx.commit()?;
    Ok(true)
}
#[derive(Default, PartialEq, Eq)]
struct Cursor {
    key: i64,
    aid: i64,
    done: bool,
}
fn state(db: &Connection, cycle: &str) -> rusqlite::Result<Cursor> {
    Ok(db
        .query_row(
            "SELECT cursor_key,cursor_aid,exhausted FROM scan_discovery_state WHERE mode='seasonal'
        AND cycle_id=?1",
            [cycle],
            |r| {
                Ok(Cursor {
                    key: r.get(0)?,
                    aid: r.get(1)?,
                    done: r.get(2)?,
                })
            },
        )
        .optional()?
        .unwrap_or(Cursor {
            key: -1,
            aid: 0,
            done: false,
        }))
}
fn queued(db: &Connection, cycle: &str) -> rusqlite::Result<i64> {
    db.query_row(
        "SELECT COUNT(*) FROM scan_tasks WHERE mode='seasonal' AND cycle_id=?1
        AND priority=4 AND state IN ('queued','leased')",
        [cycle],
        |r| r.get(0),
    )
}
fn ordering(cycle: &str) -> (u32, u32) {
    let h = cycle.bytes().fold(2_166_136_261u32, |acc, b| {
        (acc ^ u32::from(b)).wrapping_mul(16_777_619)
    });
    ((h % 1_000_000) | 1, h >> 1)
}
struct Candidate {
    aid: i64,
    name: String,
    key: i64,
    hours: Option<f64>,
}
fn read_page(players: &Path, cycle: &str, cursor: &Cursor) -> Result<Vec<Candidate>> {
    let source = Connection::open_with_flags(
        players,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    source.busy_timeout(Duration::from_millis(250))?;
    let (mult, offset) = ordering(cycle);
    let mut stmt=source.prepare("WITH ordered AS(SELECT i.aid,i.nickname,
        ((i.aid*?1+?2)&2147483647) AS order_key, CASE WHEN p.hours>=0 THEN p.hours END AS hours
        FROM player_index i LEFT JOIN players p USING(aid)
        WHERE NOT EXISTS(SELECT 1 FROM excluded_players e WHERE e.aid=i.aid))
        SELECT aid,nickname,order_key,hours FROM ordered WHERE order_key>?3 OR (order_key=?3 AND aid>?4)
        ORDER BY order_key,aid LIMIT ?5")?;
    let entries = stmt
        .query_map(params![mult, offset, cursor.key, cursor.aid, PAGE], |r| {
            Ok(Candidate {
                aid: r.get(0)?,
                name: r.get(1)?,
                key: r.get(2)?,
                hours: r.get::<_, Option<f64>>(3)?.filter(|n| n.is_finite()),
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(entries)
}
pub(crate) fn prepare(db: &mut Connection, players: &Path, cycle: &str, at: i64) -> Result<Value> {
    let requeued = day_queue(db, cycle, at)?;
    let cursor = state(db, cycle)?;
    let report =
        |discovered| json!({"supported":true,"discovered":discovered,"dailyRequeued":requeued});
    if cursor.done || queued(db, cycle)? >= MIN_NEW {
        return Ok(report(0));
    }
    let entries = read_page(players, cycle, &cursor)?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if state(&tx, cycle)? != cursor || queued(&tx, cycle)? >= MIN_NEW {
        return Ok(report(0));
    }
    for p in &entries {
        tx.execute("INSERT INTO scan_candidates(mode,cycle_id,aid,nickname,lifetime_pvp_hours,lifetime_source,
            discovered_at,updated_at) VALUES('seasonal',?1,?2,?3,?4,?5,?6,?6)
            ON CONFLICT(mode,cycle_id,aid) DO UPDATE SET nickname=excluded.nickname,
            lifetime_pvp_hours=COALESCE(scan_candidates.lifetime_pvp_hours,excluded.lifetime_pvp_hours),
            lifetime_source=COALESCE(scan_candidates.lifetime_source,excluded.lifetime_source),updated_at=excluded.updated_at",
            params![cycle,p.aid,p.name,p.hours,p.hours.map(|_|"public_cache"),at])?;
        let banned: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM player_profiles WHERE mode='seasonal'
          AND cycle_id=?1 AND aid=?2 AND confirmed_banned=1)",
            params![cycle, p.aid],
            |r| r.get(0),
        )?;
        if !banned {
            enqueue(&tx, cycle, p.aid, task_kind(p.hours), 4, None, at)?;
        }
    }
    let next = entries.last().filter(|_| entries.len() == PAGE as usize);
    tx.execute(
        "INSERT INTO scan_discovery_state(mode,cycle_id,cursor_key,cursor_aid,exhausted,updated_at)
        VALUES('seasonal',?1,?2,?3,?4,?5) ON CONFLICT(mode,cycle_id) DO UPDATE SET
        cursor_key=excluded.cursor_key,cursor_aid=excluded.cursor_aid,
        exhausted=excluded.exhausted,updated_at=excluded.updated_at",
        params![
            cycle,
            next.map_or(-1, |p| p.key),
            next.map_or(0, |p| p.aid),
            next.is_none(),
            at
        ],
    )?;
    tx.commit()?;
    Ok(report(entries.len()))
}
fn job() -> Result<Value> {
    let args = env::args_os().skip(2).collect::<Vec<_>>();
    let (history,players,cycle,at)=match args.as_slice(){
        [h,p,c] => (h,p,c,now_ms()),
        [h,p,c,t] => (h,p,c,config::timestamp(t.to_str().ok_or("invalid time")?).ok_or("invalid time")?),
        _ => return Err("usage: tarkov-backend prepare-seasonal-scanner PROGRESSION PLAYERS CYCLE [OBSERVED_AT]".into()),
    };
    let cycle = cycle
        .to_str()
        .and_then(config::cycle)
        .ok_or("invalid Seasonal cycle")?;
    let mut db = Connection::open_with_flags(
        history,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    db.busy_timeout(Duration::from_millis(250))?;
    prepare(&mut db, Path::new(players), &cycle, at)
}
pub(crate) fn run() -> i32 {
    match job() {
        Ok(report) => {
            crate::log_json(&report);
            0
        }
        Err(e) => {
            eprintln!("Seasonal scanner preparation failed: {e}");
            1
        }
    }
}
