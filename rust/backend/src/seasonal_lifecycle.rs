use crate::{config, now_ms};
use rusqlite::{Connection, OpenFlags, OptionalExtension, TransactionBehavior, params};
use serde_json::{Value, json};
use std::{env, error::Error, path::Path, time::Duration};

type Result<T> = std::result::Result<T, Box<dyn Error>>;
const PANEL: i64 = 2000;
const BANDS: usize = 8;
const MIN: i64 = 150;
const WINDOW: i64 = 72 * 60 * 60_000;
const BAND_SQL: &str = "CASE WHEN lifetime_pvp_hours<50 THEN 0 WHEN lifetime_pvp_hours<100 THEN 1
 WHEN lifetime_pvp_hours<200 THEN 2 WHEN lifetime_pvp_hours<500 THEN 3
 WHEN lifetime_pvp_hours<1000 THEN 4 WHEN lifetime_pvp_hours<2000 THEN 5
 WHEN lifetime_pvp_hours<5000 THEN 6 ELSE 7 END";
fn allocate(pop: [i64; BANDS], elapsed: i64) -> [i64; BANDS] {
    let mut output = pop.map(|n| n.min(MIN));
    let base = output.iter().sum::<i64>();
    let target = if elapsed >= WINDOW {
        PANEL
    } else {
        base + PANEL - BANDS as i64 * MIN
    }
    .min(pop.iter().sum());
    let mut left = target - base;
    while left > 0 {
        let eligible = (0..BANDS)
            .filter(|i| pop[*i] > output[*i])
            .collect::<Vec<_>>();
        let weight = eligible.iter().map(|i| pop[*i]).sum::<i64>();
        if weight == 0 {
            break;
        }
        let mut shares = eligible
            .into_iter()
            .map(|i| (i, left as f64 * pop[i] as f64 / weight as f64))
            .collect::<Vec<_>>();
        let before = left;
        for &(i, q) in &shares {
            let n = (q.floor() as i64).min(pop[i] - output[i]);
            output[i] += n;
            left -= n;
        }
        shares.sort_by(|a, b| b.1.fract().total_cmp(&a.1.fract()).then(a.0.cmp(&b.0)));
        for &(i, _) in &shares {
            if left == 0 {
                break;
            }
            if output[i] < pop[i] {
                output[i] += 1;
                left -= 1;
            }
        }
        if left == before {
            break;
        }
    }
    output
}
pub(crate) fn trusted(players: &Path, aid: i64) -> Result<Option<f64>> {
    let db = Connection::open_with_flags(
        players,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    db.busy_timeout(Duration::from_millis(250))?;
    let hours = db
        .query_row(
            "SELECT hours FROM players WHERE aid=?1 AND hours>=0
        AND NOT EXISTS(SELECT 1 FROM excluded_players WHERE aid=?1)",
            [aid],
            |r| r.get::<_, f64>(0),
        )
        .optional()?;
    Ok(hours.filter(|h| h.is_finite()))
}
pub(crate) fn panel(db: &Connection, cycle: &str, starts: i64, at: i64) -> Result<[i64; BANDS]> {
    db.execute(
        "INSERT OR IGNORE INTO scan_cohorts(mode,cycle_id,name,target_size,created_at)
        VALUES('seasonal',?1,'initial-panel',?2,?3)",
        params![cycle, PANEL, at],
    )?;
    let cohort = db.query_row(
        "SELECT id FROM scan_cohorts WHERE mode='seasonal' AND cycle_id=?1
        AND name='initial-panel'",
        [cycle],
        |r| r.get::<_, i64>(0),
    )?;
    let mut counts = [0; BANDS];
    let mut stmt=db.prepare(&format!("SELECT {BAND_SQL} AS band,COUNT(*) FROM player_profiles
      WHERE mode='seasonal' AND cycle_id=?1 AND confirmed_banned=0 AND lifetime_pvp_hours IS NOT NULL GROUP BY band"))?;
    for row in stmt.query_map([cycle], |r| Ok((r.get::<_, u8>(0)?, r.get::<_, i64>(1)?)))? {
        let (band, count) = row?;
        counts[usize::from(band)] = count;
    }
    let target = allocate(counts, at.saturating_sub(starts));
    for (band, limit) in target.iter().copied().enumerate() {
        let current = db.query_row(
            "SELECT COUNT(*) FROM scan_members WHERE mode='seasonal'
           AND cycle_id=?1 AND active=1 AND lifetime_band=?2",
            params![cycle, band as i64],
            |r| r.get::<_, i64>(0),
        )?;
        if current > limit {
            db.execute(
                "UPDATE scan_members SET active=0 WHERE rowid IN(SELECT rowid FROM scan_members
                WHERE mode='seasonal' AND cycle_id=?1 AND active=1 AND lifetime_band=?2
                ORDER BY joined_at DESC,aid DESC LIMIT ?3)",
                params![cycle, band as i64, current - limit],
            )?;
        }
        if current < limit {
            db.execute(&format!("INSERT INTO scan_members(mode,cycle_id,aid,cohort_id,lifetime_band,joined_at,active)
              SELECT 'seasonal',?1,p.aid,?4,?2,?5,1 FROM player_profiles p LEFT JOIN scan_members m
              ON m.mode=p.mode AND m.cycle_id=p.cycle_id AND m.aid=p.aid
              WHERE p.mode='seasonal' AND p.cycle_id=?1 AND p.confirmed_banned=0
               AND p.lifetime_pvp_hours IS NOT NULL AND (m.aid IS NULL OR m.active=0) AND ({BAND_SQL})=?2
              ORDER BY p.first_seen_at,p.aid LIMIT ?3
              ON CONFLICT(mode,cycle_id,aid) DO UPDATE SET cohort_id=excluded.cohort_id,
              lifetime_band=excluded.lifetime_band,joined_at=excluded.joined_at,active=1"),
              params![cycle,band as i64,limit-current,cohort,at])?;
        }
    }
    Ok(target)
}
pub(crate) fn record(
    db: &Connection,
    cycle: &str,
    aid: i64,
    nickname: &str,
    hours: Option<f64>,
    inserted: bool,
    at: i64,
) -> Result<Value> {
    let starts = db.query_row(
        "SELECT starts_at FROM season_cycles WHERE mode='seasonal'
      AND cycle_id=?1",
        [cycle],
        |r| r.get::<_, i64>(0),
    )?;
    db.execute("INSERT INTO scan_candidates(mode,cycle_id,aid,nickname,lifetime_pvp_hours,lifetime_source,
        discovered_at,updated_at) VALUES('seasonal',?1,?2,?3,?4,?5,?6,?6)
        ON CONFLICT(mode,cycle_id,aid) DO UPDATE SET nickname=excluded.nickname,
          lifetime_pvp_hours=COALESCE(scan_candidates.lifetime_pvp_hours,excluded.lifetime_pvp_hours),
          lifetime_source=COALESCE(scan_candidates.lifetime_source,excluded.lifetime_source),updated_at=excluded.updated_at",
          params![cycle,aid,nickname,hours,hours.map(|_|"public_cache"),at])?;
    db.execute(
        "UPDATE player_profiles SET lifetime_pvp_hours=COALESCE(lifetime_pvp_hours,
       (SELECT lifetime_pvp_hours FROM scan_candidates c WHERE c.mode=player_profiles.mode
         AND c.cycle_id=player_profiles.cycle_id AND c.aid=player_profiles.aid))
       WHERE mode='seasonal' AND cycle_id=?1 AND aid=?2",
        params![cycle, aid],
    )?;
    if inserted {
        db.execute("UPDATE player_profiles SET progression_eligible=((SELECT COUNT(*) FROM progression_intervals i
            WHERE i.mode=player_profiles.mode AND i.cycle_id=player_profiles.cycle_id AND i.aid=player_profiles.aid
            AND i.status='valid' AND i.pmc_raids>0)>=2)
            WHERE mode='seasonal' AND cycle_id=?1 AND aid=?2 AND confirmed_banned=0",params![cycle,aid])?;
    }
    let seats = panel(db, cycle, starts, at)?;
    let eligible = db
        .query_row(
            "SELECT progression_eligible FROM player_profiles
        WHERE mode='seasonal' AND cycle_id=?1 AND aid=?2",
            params![cycle, aid],
            |r| r.get::<_, bool>(0),
        )
        .optional()?
        .unwrap_or(false);
    Ok(json!({"cycleId":cycle,"aid":aid,"eligible":eligible,"targetSeats":seats}))
}
fn positive(v: &std::ffi::OsStr) -> Option<i64> {
    let n = v.to_str()?.parse::<i64>().ok()?;
    (1..=9_007_199_254_740_991).contains(&n).then_some(n)
}
fn task(args: &[std::ffi::OsString]) -> Result<Value> {
    let (progression,players,cycle,aid,inserted,at)=match args{
        [pr,pl,c,id,inserted] => (pr,pl,c,id,inserted,now_ms()),
        [pr,pl,c,id,inserted,at] => (pr,pl,c,id,inserted,positive(at).ok_or("invalid observedAt")?),
        _=>return Err("usage: tarkov-backend record-seasonal-capture PROGRESSION PLAYERS CYCLE AID inserted|duplicate [OBSERVED_AT]".into()),
    };
    let cycle = cycle
        .to_str()
        .and_then(config::cycle)
        .ok_or("invalid Seasonal cycle")?;
    let aid = positive(aid).ok_or("invalid Seasonal AID")?;
    let inserted = match inserted.to_str() {
        Some("inserted") => true,
        Some("duplicate") => false,
        _ => return Err("invalid capture result".into()),
    };
    let hours = trusted(Path::new(players), aid)?;
    let mut db = Connection::open_with_flags(
        progression,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    db.busy_timeout(Duration::from_millis(250))?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let nickname: String = tx.query_row(
        "SELECT nickname FROM player_profiles
       WHERE mode='seasonal' AND cycle_id=?1 AND aid=?2",
        params![cycle, aid],
        |r| r.get(0),
    )?;
    let result = record(&tx, &cycle, aid, &nickname, hours, inserted, at)?;
    tx.commit()?;
    Ok(result)
}
pub(crate) fn run() -> i32 {
    match task(&env::args_os().skip(2).collect::<Vec<_>>()) {
        Ok(report) => {
            crate::log_json(&report);
            0
        }
        Err(e) => {
            eprintln!("Seasonal capture lifecycle failed: {e}");
            1
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn keeps_minimum_slots_reserved_until_the_panel_window_ends() {
        let input = [5000, 5000, 0, 0, 0, 0, 0, 0];
        assert_eq!(allocate(input, 0), [550, 550, 0, 0, 0, 0, 0, 0]);
        assert_eq!(allocate(input, WINDOW), [1000, 1000, 0, 0, 0, 0, 0, 0]);
    }
}
