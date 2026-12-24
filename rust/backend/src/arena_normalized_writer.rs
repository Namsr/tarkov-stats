use crate::{arena_wire, now_ms, snapshot_capture};
use rusqlite::{
    Connection, OpenFlags, OptionalExtension, TransactionBehavior, params_from_iter,
    types::Value as SqlValue,
};
use serde::Serialize;
use serde_json::{Value, json};
use std::{env, error::Error, ffi::OsString, io::Read, path::Path, time::Duration};

type AnyResult<T> = Result<T, Box<dyn Error>>;
const LIMIT: usize = 8 * 1024 * 1024;
const MAX_SAFE: i64 = 9_007_199_254_740_991;
const MODES: [&str; 6] = [
    "overall",
    "teamFight",
    "lastHero",
    "checkpoint",
    "blastGang",
    "shootOutDuo",
];
pub(crate) const COUNTERS: [(&str, &str); 16] = [
    ("matches", "games_count"),
    ("wins", "arena_wins"),
    ("losses", "arena_losses"),
    ("kills", "kills"),
    ("deaths", "deaths"),
    ("assists", "assists"),
    ("headshots", "headshots"),
    ("damage", "damage_dealt"),
    ("round_mvp", "round_mvp_count"),
    ("match_mvp", "match_mvp_count"),
    ("current_kill_streak", "current_kill_streak"),
    ("max_kill_streak", "max_kill_streak"),
    ("current_win_streak", "current_win_streak"),
    ("max_win_streak", "max_win_streak"),
    ("current_loss_streak", "current_loss_streak"),
    ("max_loss_streak", "max_loss_streak"),
];
pub(crate) const METRICS: [&str; 5] = [
    "kd_ratio",
    "win_rate",
    "headshot_rate",
    "kills_per_match",
    "damage_per_match",
];
const PREFIX: [&str; 3] = ["aid", "arena_mode", "hours"];
const SUFFIX: [&str; 5] = [
    "best_arp",
    "upstream_version",
    "parser_version",
    "raw_json",
    "fetched_at",
];

#[derive(Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Summary {
    pub(crate) aid: i64,
    pub(crate) upstream_version: i64,
    pub(crate) current_rows: usize,
    pub(crate) history_rows: usize,
    pub(crate) excluded: bool,
}
fn version(value: &Value) -> Option<i64> {
    value
        .as_f64()
        .filter(|n| n.fract() == 0.0 && *n > 0.0 && *n <= MAX_SAFE as f64)
        .map(|n| n as i64)
}
fn sql_num(v: &Value) -> SqlValue {
    v.as_f64().map_or(SqlValue::Null, SqlValue::Real)
}
pub(crate) struct LeaseGuard<'a> {
    pub(crate) owner: &'a str,
    pub(crate) max_age: i64,
}
#[derive(Debug)]
pub(crate) struct LeaseLost;
impl std::fmt::Display for LeaseLost {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        out.write_str("Arena profile sync lease was lost")
    }
}
impl Error for LeaseLost {}
pub(crate) fn lease_guard(db: &Connection, guard: &LeaseGuard<'_>) -> AnyResult<()> {
    let table=db.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='arena_profile_sync_lease' AND type='table')",[],|row|row.get::<_,bool>(0))?;
    if !table {
        return Err(LeaseLost.into());
    }
    let lease: Option<(String, i64)> = db
        .query_row(
            "SELECT owner,heartbeat_at FROM arena_profile_sync_lease WHERE id=1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    if lease.is_some_and(|(owner, heartbeat)| {
        owner == guard.owner && (0..=guard.max_age).contains(&now_ms().saturating_sub(heartbeat))
    }) {
        Ok(())
    } else {
        Err(LeaseLost.into())
    }
}
fn write(path: &Path, raw: &Value, at: i64, lease: Option<LeaseGuard<'_>>) -> AnyResult<Summary> {
    let parsed = arena_wire::parse(raw)?;
    let profile = &parsed["stats"]["arenaProfile"];
    let aid = version(&profile["aid"]).ok_or("Arena account ID is missing or invalid")?;
    let upstream = version(&profile["profileUpdatedAt"])
        .ok_or("Arena upstream timestamp is missing or invalid")?;
    let mut result = Summary {
        aid,
        upstream_version: upstream,
        ..Summary::default()
    };
    let mut db = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    db.busy_timeout(Duration::from_millis(250))?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if let Some(guard) = &lease {
        lease_guard(&tx, guard)?;
    }
    result.excluded = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM excluded_players WHERE aid=?1)",
        [aid],
        |r| r.get(0),
    )?;
    if result.excluded {
        return Ok(result);
    }

    write_rows(&tx, &parsed, at, &mut result)?;
    if let Some(name) = parsed["stats"]["nickname"].as_str() {
        crate::nickname_history::record_arena_observation(&tx, aid, name, at, upstream)?;
    }
    tx.commit()?;
    Ok(result)
}
pub(crate) fn write_rows(
    tx: &Connection,
    parsed: &Value,
    at: i64,
    result: &mut Summary,
) -> AnyResult<()> {
    let profile = &parsed["stats"]["arenaProfile"];
    let aid = result.aid;
    let upstream = result.upstream_version;
    let parser_version = profile["parserVersion"]
        .as_i64()
        .ok_or("Arena parser version missing")?;
    let columns: Vec<_> = PREFIX
        .into_iter()
        .chain(COUNTERS.map(|(_, col)| col))
        .chain(METRICS)
        .chain(SUFFIX)
        .collect();
    let raw_bind = std::iter::repeat_n("?", columns.len())
        .collect::<Vec<_>>()
        .join(",");
    let updates = columns[2..]
        .iter()
        .map(|name| format!("{name}=excluded.{name}"))
        .collect::<Vec<_>>()
        .join(",");
    let names = columns.join(",");
    let mut current=tx.prepare(&format!("INSERT INTO arena_mode_stats({names}) VALUES({raw_bind})
        ON CONFLICT(aid,arena_mode) DO UPDATE SET {updates}
        WHERE excluded.upstream_version>arena_mode_stats.upstream_version
        OR (excluded.upstream_version=arena_mode_stats.upstream_version AND excluded.parser_version>=arena_mode_stats.parser_version)"))?;
    let mut history = tx.prepare(&format!(
        "INSERT OR IGNORE INTO arena_mode_stats_history({names}) VALUES({raw_bind})"
    ))?;
    let compress = env::var("STORAGE_JSON_COMPRESSION").as_deref() == Ok("true");
    for mode in MODES {
        let row = if mode == "overall" {
            &profile["overall"]
        } else {
            &profile["modes"][mode]
        };
        let hours = &profile["overall"]["hours"];
        let arp = if mode == "overall" {
            &row["bestArp"]
        } else {
            &Value::Null
        };
        let mut normalized = json!({
            "mode":mode,"hours":hours,"counters":row["counters"],"metrics":row["metrics"],"bestArp":arp
        });
        if mode == "overall" {
            normalized["source"] = row["source"].clone();
        }
        let raw_envelope =
            json!({"sourceCounters":parsed["rawCounters"][mode],"normalized":normalized});
        let data = snapshot_capture::packed(
            raw_envelope
                .as_object()
                .expect("Arena wire snapshot object"),
            compress,
        )?;
        let mut values = vec![
            SqlValue::Integer(aid),
            SqlValue::Text(mode.into()),
            sql_num(hours),
        ];
        values.extend(COUNTERS.map(|(key, _)| sql_num(&row["counters"][key])));
        values.extend(METRICS.map(|key| sql_num(&row["metrics"][key])));
        values.extend([
            sql_num(arp),
            SqlValue::Integer(upstream),
            SqlValue::Integer(parser_version),
            SqlValue::Text(data),
            SqlValue::Integer(at),
        ]);
        result.current_rows += current.execute(params_from_iter(values.iter()))?;
        result.history_rows += history.execute(params_from_iter(values.iter()))?;
    }
    drop(history);
    drop(current);
    Ok(())
}
fn args() -> AnyResult<(OsString, i64, Option<String>)> {
    let mut args = env::args_os().skip(2);
    let path = args.next().ok_or("missing Arena storage database path")?;
    let mut at = None;
    let mut owner = None;
    while let Some(flag) = args.next() {
        let value = args
            .next()
            .and_then(|v| v.into_string().ok())
            .ok_or("missing Arena writer option value")?;
        match flag.to_str() {
            Some("--captured-at") if at.is_none() => {
                let ms = value.parse::<i64>()?;
                if !(1..=MAX_SAFE).contains(&ms) {
                    return Err("invalid Arena capture timestamp".into());
                }
                at = Some(ms);
            }
            Some("--lease-owner") if owner.is_none() && !value.is_empty() && value.len() <= 128 => {
                owner = Some(value);
            }
            _ => return Err("unknown, duplicate or invalid Arena writer option".into()),
        }
    }
    Ok((path, at.unwrap_or_else(now_ms), owner))
}
fn execute() -> AnyResult<Summary> {
    let (path, at, owner) = args()?;
    let lease = match owner.as_deref() {
        Some(owner) => {
            let max_age = env::var("ARENA_PROFILE_SYNC_LEASE_MS")
                .ok()
                .filter(|v| !v.is_empty())
                .map(|v| v.parse::<i64>())
                .transpose()?
                .unwrap_or(30 * 60_000);
            if !(1..=86_400_000).contains(&max_age) {
                return Err("invalid Arena lease lifetime".into());
            }
            Some(LeaseGuard { owner, max_age })
        }
        None => None,
    };
    let mut bytes = Vec::new();
    std::io::stdin()
        .lock()
        .take((LIMIT + 1) as u64)
        .read_to_end(&mut bytes)?;
    if bytes.len() > LIMIT {
        return Err("Arena writer input exceeds maximum size".into());
    }
    let raw = serde_json::from_slice::<Value>(&bytes).map_err(|_| "invalid Arena profile JSON")?;
    write(Path::new(&path), &raw, at, lease)
}
pub(crate) fn run() -> i32 {
    match execute() {
        Ok(summary) => {
            crate::log_json(
                &serde_json::to_value(summary).expect("serializable Arena writer summary"),
            );
            0
        }
        Err(error) => {
            eprintln!("Arena normalized writer failed: {error}");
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
