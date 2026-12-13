use crate::{config, now_ms, seasonal_lifecycle};
use rusqlite::{Connection, OpenFlags, OptionalExtension, TransactionBehavior, params};
use serde_json::{Value, json};
use std::{collections::HashSet, env, error::Error, path::Path, time::Duration};

type Result<T> = std::result::Result<T, Box<dyn Error>>;
const MAX_JSON: usize = 8 * 1024 * 1024;
pub(crate) struct Linked {
    pub(crate) hours: f64,
    pub(crate) achievement_ids: Vec<String>,
    pub(crate) version: Option<i64>,
}
pub(crate) fn record(
    db: &mut Connection,
    cycle: &str,
    aid: i64,
    input: Linked,
    at: i64,
) -> Result<bool> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let applied = record_locked(&tx, cycle, aid, input, at)?;
    tx.commit()?;
    Ok(applied)
}
pub(crate) fn record_locked(
    tx: &Connection,
    cycle: &str,
    aid: i64,
    input: Linked,
    at: i64,
) -> Result<bool> {
    if !input.hours.is_finite() || input.hours < 0.0 {
        return Err("invalid trusted Regular PvP hours".into());
    }
    let mut seen = HashSet::new();
    let ids = input
        .achievement_ids
        .iter()
        .filter(|id| seen.insert(id.as_str()))
        .collect::<Vec<_>>();
    let ach = serde_json::to_string(&ids)?;
    if ach.len() > MAX_JSON {
        return Err("linked achievement data exceeds size limit".into());
    }
    let start: i64 = tx.query_row(
        "SELECT starts_at FROM season_cycles WHERE mode='seasonal' AND cycle_id=?1",
        [cycle],
        |r| r.get(0),
    )?;
    tx.execute("INSERT INTO scan_candidates(mode,cycle_id,aid,lifetime_pvp_hours,lifetime_source,discovered_at,updated_at)
     VALUES('seasonal',?1,?2,?3,'linked_pvp',?4,?4) ON CONFLICT(mode,cycle_id,aid) DO UPDATE SET
     lifetime_pvp_hours=COALESCE(scan_candidates.lifetime_pvp_hours,excluded.lifetime_pvp_hours),
     lifetime_source=COALESCE(scan_candidates.lifetime_source,excluded.lifetime_source),updated_at=excluded.updated_at",
     params![cycle,aid,input.hours,at])?;
    let applied=tx.execute("UPDATE player_profiles SET lifetime_pvp_hours=?3,linked_pvp_achievements=?4,
       linked_pvp_achievement_count=?5,linked_pvp_profile_updated_at=?6
       WHERE mode='seasonal' AND cycle_id=?1 AND aid=?2 AND confirmed_banned=0
       AND ((?6 IS NULL AND linked_pvp_profile_updated_at IS NULL AND lifetime_pvp_hours IS NULL)
        OR (?6 IS NOT NULL AND (linked_pvp_profile_updated_at IS NULL OR linked_pvp_profile_updated_at<=?6)))",
       params![cycle,aid,input.hours,ach,ids.len() as i64,input.version])?!=0;
    seasonal_lifecycle::panel(tx, cycle, start, at)?;
    Ok(applied)
}
fn read(path: &Path, aid: i64) -> Result<Option<Linked>> {
    let db = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    db.busy_timeout(Duration::from_millis(250))?;
    let row = db
        .query_row(
            "SELECT hours,achievements,profile_updated_at FROM players WHERE aid=?1 AND hours>=0
      AND NOT EXISTS(SELECT 1 FROM excluded_players WHERE aid=?1)",
            [aid],
            |r| {
                Ok((
                    r.get::<_, f64>(0)?,
                    r.get::<_, Option<String>>(1)?,
                    r.get::<_, Option<i64>>(2)?,
                ))
            },
        )
        .optional()?;
    let Some((hours, ach, version)) = row else {
        return Ok(None);
    };
    let achievement_ids = match ach {
        None => Vec::new(),
        Some(ach) => {
            if ach.len() > MAX_JSON {
                return Err("stored linked achievements exceed size limit".into());
            }
            let value: Vec<Value> = serde_json::from_str(&ach)?;
            value
                .into_iter()
                .filter_map(|id| id.as_str().map(str::to_owned))
                .collect()
        }
    };
    Ok(Some(Linked {
        hours,
        achievement_ids,
        version: version.filter(|n| *n > 0),
    }))
}
fn positive(value: &std::ffi::OsStr) -> Option<i64> {
    let n = value.to_str()?.parse::<i64>().ok()?;
    (1..=9_007_199_254_740_991).contains(&n).then_some(n)
}
fn run_job() -> Result<Value> {
    let args = env::args_os().skip(2).collect::<Vec<_>>();
    let (path,players,cycle,aid,at)=match args.as_slice(){
       [h,p,c,a] => (h,p,c,a,now_ms()),
       [h,p,c,a,at] =>(h,p,c,a,positive(at).ok_or("invalid observedAt")?),
       _=>return Err("usage: tarkov-backend associate-seasonal-pvp PROGRESSION PLAYERS CYCLE AID [OBSERVED_AT]".into()),
    };
    let cycle = cycle
        .to_str()
        .and_then(config::cycle)
        .ok_or("invalid Seasonal cycle")?;
    let aid = positive(aid).ok_or("invalid account ID")?;
    let Some(input) = read(Path::new(players), aid)? else {
        return Ok(json!({"found":false,"linked":false}));
    };
    let mut db = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    db.busy_timeout(Duration::from_millis(250))?;
    let version = input.version;
    let applied = record(&mut db, &cycle, aid, input, at)?;
    Ok(json!({"found":true,"linked":applied,"profileUpdatedAt":version}))
}
pub(crate) fn run() -> i32 {
    match run_job() {
        Ok(report) => {
            crate::log_json(&report);
            0
        }
        Err(e) => {
            eprintln!("Seasonal linked PvP write failed: {e}");
            1
        }
    }
}
