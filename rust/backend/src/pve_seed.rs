use crate::{
    now_ms, progression_aggregates,
    progression_timeline::stats_json,
    snapshot_capture,
    snapshot_normalization::{self, Mode},
    tarkov_profile_parser,
};
use chrono::{DateTime, Utc};
use rusqlite::{
    Connection, OpenFlags, OptionalExtension, TransactionBehavior, params, params_from_iter,
    types::Value as SqlValue,
};
use serde::Serialize;
use serde_json::Value;
use std::{env, error::Error, path::Path, time::Duration};

type AnyResult<T> = Result<T, Box<dyn Error>>;
const MAX_SAFE: i64 = 9_007_199_254_740_991;
const KEYS: [&str; 7] = [
    "experience",
    "pmcRaids",
    "scavRaids",
    "pmcSurvived",
    "pmcDeaths",
    "pmcKills",
    "killedPmc",
];
const PROJECTION: [&str; 17] = [
    "nickname",
    "side",
    "prestige",
    "level",
    "experience",
    "hoursPlayed",
    "totalRaids",
    "pmcRaids",
    "scavRaids",
    "survivedRaids",
    "deaths",
    "pmcDeaths",
    "totalKills",
    "killedPmc",
    "runThrough",
    "longestWinStreak",
    "achievementsCount",
];
const STORE: &str = "INSERT INTO progression_snapshots(
    mode,cycle_id,aid,profile_updated_at,upstream_updated_at,captured_at,local_date,series_id,
    nickname,side,prestige,level,experience,hours,total_raids,pmc_raids,scav_raids,survived,
    deaths,pmc_deaths,total_kills,killed_pmc,run_through,longest_win_streak,achv_count,achievements,stats_json
  ) VALUES('pve','persistent',?1,?2,?2,?3,?4,1,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,
    ?15,?16,?17,?18,?19,?20,?21,?22,?23)";
#[derive(Default, Serialize)]
pub(crate) struct Summary {
    scanned: usize,
    inserted: usize,
    skipped: usize,
}
fn scalar(value: Option<&Value>) -> AnyResult<SqlValue> {
    Ok(match value {
        None | Some(Value::Null) => SqlValue::Null,
        Some(Value::String(s)) => SqlValue::Text(s.clone()),
        Some(Value::Number(n)) => match n.as_i64() {
            Some(n) => SqlValue::Integer(n),
            None => SqlValue::Real(n.as_f64().ok_or("invalid PvE snapshot number")?),
        },
        _ => return Err("unsupported SQLite field in PvE snapshot".into()),
    })
}
pub(crate) fn seed(players: &Path, progression: &Path) -> AnyResult<Summary> {
    let players = players.canonicalize()?;
    let progression = progression.canonicalize()?;
    if players == progression {
        return Err("players and progression must use separate databases".into());
    }
    let source = Connection::open_with_flags(
        players,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    source.busy_timeout(Duration::from_millis(250))?;
    let mut history = Connection::open_with_flags(
        progression,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    history.busy_timeout(Duration::from_millis(250))?;
    history.execute_batch("PRAGMA foreign_keys=ON; PRAGMA temp_store=FILE")?;

    let mut select = source.prepare(
        "SELECT aid,profile_updated_at,fetched_at,stats_json,achievements
         FROM mode_players WHERE mode='pve' ORDER BY aid",
    )?;
    let mut source_rows = select.query([])?;
    let tx = history.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let mut exists = tx.prepare(
        "SELECT 1 FROM progression_snapshots
           WHERE mode='pve' AND cycle_id='persistent' AND aid=?1 LIMIT 1",
    )?;
    let mut insert = tx.prepare(STORE)?;
    let compress = env::var("STORAGE_JSON_COMPRESSION").as_deref() == Ok("true");
    let mut result = Summary::default();
    while let Some(row) = source_rows.next()? {
        result.scanned += 1;
        let (Ok(aid), Ok(version), Ok(captured)) = (
            row.get::<_, i64>(0),
            row.get::<_, i64>(1),
            row.get::<_, i64>(2),
        ) else {
            continue;
        };
        if !(1..=MAX_SAFE).contains(&aid) || version <= 0 || captured <= 0 {
            continue;
        }
        if exists
            .query_row([aid], |r| r.get::<_, i64>(0))
            .optional()?
            .is_some()
        {
            continue;
        }
        let Some(date) = DateTime::<Utc>::from_timestamp_millis(version) else {
            continue;
        };
        let Some(stats) = row.get_ref(3)?.as_str().ok().and_then(stats_json::decode) else {
            continue;
        };
        if KEYS.iter().any(|key| {
            stats
                .get(*key)
                .and_then(tarkov_profile_parser::number)
                .is_none_or(|n| n < 0.0)
        }) {
            continue;
        }
        let achievements = row
            .get_ref(4)?
            .as_str()
            .ok()
            .and_then(|raw| serde_json::from_str::<Vec<Value>>(raw).ok())
            .unwrap_or_default();
        let achievements: Vec<_> = achievements.iter().filter_map(Value::as_str).collect();
        let mut values = vec![
            SqlValue::Integer(aid),
            SqlValue::Integer(version),
            SqlValue::Integer(captured),
            SqlValue::Text(date.format("%Y-%m-%d").to_string()),
        ];
        for field in PROJECTION {
            values.push(scalar(stats.get(field))?);
        }
        values.push(SqlValue::Text(serde_json::to_string(&achievements)?));
        values.push(SqlValue::Text(snapshot_capture::packed(&stats, compress)?));
        insert.execute(params_from_iter(values))?;
        result.inserted += 1;
    }
    drop(insert);
    drop(exists);
    drop(source_rows);
    result.skipped = result.scanned - result.inserted;
    if result.inserted > 0 {
        let mut found = tx.prepare(
            "SELECT DISTINCT aid FROM progression_snapshots
          WHERE mode=?1 AND cycle_id='persistent' ORDER BY aid",
        )?;
        let ids = found
            .query_map(params![Mode::Pve.as_str()], |r| r.get::<_, i64>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        drop(found);
        for aid in ids {
            snapshot_normalization::normalize_one(&tx, Mode::Pve, aid)?;
        }
        progression_aggregates::refresh_pve_bootstrap(&tx, now_ms())?;
    }
    tx.commit()?;
    Ok(result)
}
pub(crate) fn run() -> i32 {
    let args: Vec<_> = env::args_os().skip(2).collect();
    let [players, progression] = args.as_slice() else {
        eprintln!("usage: tarkov-backend seed-pve-progression-baselines PLAYERS PROGRESSION");
        return 2;
    };
    match seed(Path::new(players), Path::new(progression)) {
        Ok(result) => {
            crate::log_json(&serde_json::to_value(result).expect("serializable seed counters"));
            0
        }
        Err(error) => {
            eprintln!("PvE baseline bootstrap failed: {error}");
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
