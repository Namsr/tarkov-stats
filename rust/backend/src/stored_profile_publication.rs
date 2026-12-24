use crate::{
    arena, config,
    snapshot_capture::{self, Input},
    snapshot_normalization::Mode,
    snapshot_upstream::{self, Prepared},
    tarkov_profile_parser,
};
use rusqlite::{
    Connection, OpenFlags, TransactionBehavior, params, params_from_iter, types::Value as SqlValue,
};
use serde::Serialize;
use serde_json::{Value, json};
use std::{collections::HashSet, env, error::Error, io::Read, path::Path, time::Duration};

const MAX_JSON: u64 = 8 * 1024 * 1024;
const MAX_SAFE: i64 = 9_007_199_254_740_991;
const FIELDS: &[(&str, &str)] = &[
    ("aid", ""),
    ("nickname", "nickname"),
    ("side", "side"),
    ("prestige", "prestige"),
    ("level", "level"),
    ("experience", "experience"),
    ("hours", "hoursPlayed"),
    ("bracket_key", ""),
    ("total_raids", "totalRaids"),
    ("pmc_raids", "pmcRaids"),
    ("scav_raids", "scavRaids"),
    ("survived", "survivedRaids"),
    ("deaths", "deaths"),
    ("pmc_deaths", "pmcDeaths"),
    ("total_kills", "totalKills"),
    ("killed_pmc", "killedPmc"),
    ("pmc_killed_pmc", "pmcKilledPmc"),
    ("run_through", "runThrough"),
    ("longest_win_streak", "longestWinStreak"),
    ("kd_ratio", "kdRatio"),
    ("pmc_kd_ratio", "pmcKdRatio"),
    ("survival_rate", "survivalRate"),
    ("kills_per_raid", "killsPerRaid"),
    ("pmc_survival_rate", "pmcSurvivalRate"),
    ("pmc_kills_per_raid", "pmcKillsPerRaid"),
    ("achv_count", "achievementsCount"),
    ("achievements", ""),
    ("profile_updated_at", ""),
    ("last_played_at", "lastPlayedAt"),
    ("pvp_stats_known", "pvpStatsKnown"),
    ("pvp_stats_version", "pvpStatsVersion"),
    ("fetched_at", ""),
    ("risk_raids", "raids"),
    ("risk_deaths", "deaths"),
    ("risk_survived", "survived"),
    ("risk_kills", "kills"),
    ("risk_killed_pmc", "killedPmc"),
    ("risk_streak", "streak"),
    ("risk_prestige", "prestige"),
    ("risk_parser_version", "pvpStatsParserVersion"),
];
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Outcome {
    pub(crate) state: &'static str,
    profile_updated_at: i64,
}

fn bracket(hours: f64) -> String {
    let hours = if hours.is_finite() && hours > 0.0 {
        hours
    } else {
        0.0
    };
    if hours >= 10000.0 {
        return "10000+".into();
    }
    let step = if hours < 2000.0 { 50 } else { 100 };
    let lo = (hours as i64 / step) * step;
    format!("{lo}-{}", lo + step)
}
fn sql_value(value: Option<&Value>) -> SqlValue {
    match value {
        Some(Value::String(text)) => SqlValue::Text(text.clone()),
        Some(Value::Number(number)) => number
            .as_f64()
            .filter(|v| v.is_finite())
            .map_or(SqlValue::Null, SqlValue::Real),
        Some(Value::Bool(value)) => SqlValue::Integer(i64::from(*value)),
        _ => SqlValue::Null,
    }
}
fn selected(input: &Input, now: i64, arena_profile: bool) -> Result<Vec<SqlValue>, Box<dyn Error>> {
    let hours = input
        .stats
        .get("hoursPlayed")
        .and_then(Value::as_f64)
        .unwrap_or(0.0);
    let known = (input.stats.get("pvpStatsKnown") == Some(&Value::Bool(true))) as i64;
    let version = input
        .stats
        .get("pvpStatsVersion")
        .and_then(Value::as_i64)
        .filter(|n| (0..=MAX_SAFE).contains(n))
        .unwrap_or(0);
    let ids = serde_json::to_string(&input.achievement_ids)?;
    let risk = input
        .stats
        .get("regularRiskInputs")
        .and_then(Value::as_object);
    Ok(FIELDS
        .iter()
        .map(|(column, key)| match *column {
            "aid" => SqlValue::Integer(input.aid),
            "achievements" => SqlValue::Text(ids.clone()),
            "bracket_key" => SqlValue::Text(bracket(hours)),
            "profile_updated_at" => SqlValue::Integer(input.upstream_updated_at),
            "fetched_at" => SqlValue::Integer(now),
            "last_played_at" => input
                .stats
                .get(*key)
                .and_then(Value::as_f64)
                .filter(|n| n.is_finite() && *n > 0.0)
                .map_or(SqlValue::Null, SqlValue::Real),
            "pvp_stats_known" => SqlValue::Integer(known),
            "pvp_stats_version" => SqlValue::Integer(version),
            "risk_parser_version" => input
                .stats
                .get(*key)
                .and_then(Value::as_i64)
                .map_or(SqlValue::Integer(0), SqlValue::Integer),
            "risk_prestige" if arena_profile => input
                .stats
                .get("prestige")
                .and_then(Value::as_f64)
                .filter(|n| n.fract() == 0.0 && *n > 0.0 && *n <= MAX_SAFE as f64)
                .map_or(SqlValue::Null, SqlValue::Real),
            s if s.starts_with("risk_") => sql_value(risk.and_then(|risk| risk.get(*key))),
            _ => sql_value(input.stats.get(*key)),
        })
        .collect())
}
fn table_exists(db: &Connection, name: &str) -> rusqlite::Result<bool> {
    db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name=?1 AND type='table')",
        [name],
        |r| r.get(0),
    )
}
fn upsert(
    db: &Connection,
    mode: Option<&'static str>,
    input: &Input,
    at: i64,
    compressed: bool,
) -> Result<bool, Box<dyn Error>> {
    let regular = mode.is_none();
    let table = if regular { "players" } else { "mode_players" };
    let mut cols = FIELDS.iter().map(|(col, _)| *col).collect::<Vec<_>>();
    let mut values = selected(input, at, mode == Some("arena"))?;
    let conflict = if regular {
        "aid"
    } else {
        cols.extend(["mode", "stats_json"]);
        values.push(SqlValue::Text(mode.expect("cross-section mode").into()));
        values.push(SqlValue::Text(snapshot_capture::packed(
            &input.stats,
            compressed,
        )?));
        "mode,aid"
    };
    let args = vec!["?"; cols.len()].join(",");
    let assign = cols
        .iter()
        .filter(|col| !matches!(**col, "mode" | "aid"))
        .map(|column| format!("{column}=excluded.{column}"))
        .collect::<Vec<_>>()
        .join(",");
    let query=format!("INSERT INTO {table} ({}) VALUES({args})
        ON CONFLICT({conflict}) DO UPDATE SET {assign}
        WHERE excluded.profile_updated_at>{table}.profile_updated_at OR
         (excluded.profile_updated_at={table}.profile_updated_at AND excluded.pvp_stats_version>={table}.pvp_stats_version)",
        cols.join(","));
    Ok(db.execute(&query, params_from_iter(values))? > 0)
}
fn owners(db: &Connection, input: &Input) -> rusqlite::Result<()> {
    let hours = input
        .stats
        .get("hoursPlayed")
        .and_then(Value::as_f64)
        .unwrap_or(0.0);
    let wanted = if hours.is_finite() && hours > 0.0 {
        input
            .achievement_ids
            .iter()
            .map(String::as_str)
            .collect::<HashSet<_>>()
    } else {
        HashSet::new()
    };
    let mut stmt =
        db.prepare("SELECT ach_id,hours FROM regular_risk_achievement_owners WHERE aid=?1")?;
    let old = stmt
        .query_map([input.aid], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, f64>(1)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    if old.len() != wanted.len()
        || old
            .iter()
            .any(|(id, at)| *at != hours || !wanted.contains(id.as_str()))
    {
        db.execute(
            "DELETE FROM regular_risk_achievement_owners WHERE aid=?1",
            [input.aid],
        )?;
        let mut stmt = db.prepare(
            "INSERT INTO regular_risk_achievement_owners(aid,ach_id,hours) VALUES(?1,?2,?3)",
        )?;
        for id in wanted {
            stmt.execute(params![input.aid, id, hours])?;
        }
    }
    Ok(())
}
fn search(
    db: &Connection,
    mode: Option<&'static str>,
    input: &Input,
    at: i64,
) -> rusqlite::Result<()> {
    let regular = mode.is_none();
    let (index, table, where_mode) = match mode {
        None => ("player_index", "players", "1=1"),
        Some("arena") => ("arena_player_index", "arena_players", "mode='arena'"),
        Some(_) => ("pve_player_index", "pve_players", "mode='pve'"),
    };
    if !table_exists(db, index)? {
        return Ok(());
    }
    let previous = format!("{index}_previous");
    let empty: bool = !db.query_row(
        &format!("SELECT EXISTS(SELECT 1 FROM {index} WHERE {where_mode} LIMIT 1)"),
        [],
        |r| r.get::<_, bool>(0),
    )?;
    let columns = if regular {
        "aid,nickname,nickname_lower,synced_at"
    } else {
        "mode,aid,nickname,nickname_lower,synced_at"
    };
    if empty && table_exists(db, &previous)? {
        // Restoring a complete reserve must not turn a single direct lookup
        // into a partial replacement, nor resurrect locally excluded AIDs.
        db.execute(&format!("INSERT INTO {index} ({columns}) SELECT {columns} FROM {previous}
            WHERE {where_mode} AND NOT EXISTS(SELECT 1 FROM excluded_players e WHERE e.aid={previous}.aid)"),[])?;
    }
    let conflict = if regular { "aid" } else { "mode,aid" };
    let prefix = match mode {
        None => "",
        Some("arena") => "'arena',",
        Some(_) => "'pve',",
    };
    let nick = input
        .stats
        .get("nickname")
        .and_then(Value::as_str)
        .unwrap_or("Unknown");
    crate::nickname_history::retain_index_name(
        db,
        index,
        mode.unwrap_or("regular"),
        "persistent",
        input.aid,
        nick,
    )?;
    let saved = format!(
        "INSERT INTO {index} ({columns}) SELECT {prefix}?1,?2,?3,?4 WHERE EXISTS(
          SELECT 1 FROM {table} WHERE {where_mode} AND aid=?1 AND profile_updated_at=?5)
         ON CONFLICT({conflict}) DO UPDATE SET nickname=excluded.nickname,
         nickname_lower=excluded.nickname_lower,synced_at=excluded.synced_at"
    );
    db.execute(
        &saved,
        params![
            input.aid,
            nick,
            config::trim(nick).to_lowercase(),
            at,
            input.upstream_updated_at
        ],
    )?;
    Ok(())
}
pub(crate) fn write(
    path: &Path,
    mode: Mode,
    input: &Input,
    at: i64,
) -> Result<Outcome, Box<dyn Error>> {
    if !snapshot_capture::checked_input(input)
        || !input.stats.get("nickname").is_some_and(Value::is_string)
        || !input.stats.get("side").is_some_and(Value::is_string)
    {
        return Err("invalid normalized player profile".into());
    }
    let mut db = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    db.busy_timeout(Duration::from_millis(250))?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let outcome = |state| Outcome {
        state,
        profile_updated_at: input.upstream_updated_at,
    };
    let excluded: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM excluded_players WHERE aid=?1)",
        [input.aid],
        |r| r.get(0),
    )?;
    if excluded {
        return Ok(outcome("excluded"));
    }
    let table = if matches!(mode, Mode::Regular) {
        "players"
    } else {
        "pve_players"
    };
    let cap = env::var("MAX_PLAYERS")
        .ok()
        .map_or(200_000.0, |value| arena::number(&value).unwrap_or(0.0));
    if cap > 0.0
        && !tx.query_row(
            &format!("SELECT EXISTS(SELECT 1 FROM {table} WHERE aid=?1)"),
            [input.aid],
            |r| r.get::<_, bool>(0),
        )?
    {
        let population: i64 =
            tx.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0))?;
        if population as f64 >= cap {
            return Ok(outcome("population_limit"));
        }
    }
    let cross_section = matches!(mode, Mode::Pve).then_some("pve");
    let old_name = crate::nickname_history::previous_profile(
        &tx,
        cross_section.unwrap_or("regular"),
        "persistent",
        input.aid,
    )?;
    let changed = upsert(
        &tx,
        cross_section,
        input,
        at,
        env::var("STORAGE_JSON_COMPRESSION").as_deref() == Ok("true"),
    )?;
    if changed {
        crate::nickname_history::retain_profile_name(
            &tx,
            cross_section.unwrap_or("regular"),
            "persistent",
            input.aid,
            old_name,
            input.stats["nickname"].as_str().unwrap_or("Unknown"),
        )?;
        if matches!(mode, Mode::Regular) {
            owners(&tx, input)?;
        }
        search(&tx, cross_section, input, at)?;
    }
    tx.commit()?;
    Ok(outcome(if changed { "updated" } else { "stale" }))
}
pub(crate) fn publish_arena_locked(
    db: &Connection,
    input: &Input,
    at: i64,
) -> Result<&'static str, Box<dyn Error>> {
    if !input.stats.get("nickname").is_some_and(Value::is_string)
        || !input.stats.get("side").is_some_and(Value::is_string)
    {
        return Err("invalid Arena profile header".into());
    }
    let cap = env::var("MAX_PLAYERS")
        .ok()
        .map_or(200_000.0, |v| arena::number(&v).unwrap_or(0.0));
    if cap > 0.0
        && !db.query_row(
            "SELECT EXISTS(SELECT 1 FROM arena_players WHERE aid=?1)",
            [input.aid],
            |r| r.get::<_, bool>(0),
        )?
    {
        let n: i64 = db.query_row("SELECT COUNT(*) FROM arena_players", [], |r| r.get(0))?;
        if n as f64 >= cap {
            return Ok("population_limit");
        }
    }
    let old_name = crate::nickname_history::previous_profile(db, "arena", "persistent", input.aid)?;
    let changed = upsert(
        db,
        Some("arena"),
        input,
        at,
        env::var("STORAGE_JSON_COMPRESSION").as_deref() == Ok("true"),
    )?;
    if changed {
        crate::nickname_history::retain_profile_name(
            db,
            "arena",
            "persistent",
            input.aid,
            old_name,
            input.stats["nickname"].as_str().unwrap_or("Unknown"),
        )?;
        search(db, Some("arena"), input, at)?;
    }
    Ok(if changed { "updated" } else { "stale" })
}
fn publish(path: &Path, mode: Mode, aid: i64, expected: i64) -> Result<Value, Box<dyn Error>> {
    let mut bytes = Vec::new();
    std::io::stdin()
        .lock()
        .take(MAX_JSON + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_JSON {
        return Err("raw profile input too large".into());
    }
    match snapshot_upstream::prepare(&bytes, aid, mode, expected)? {
        Prepared::Unchanged(result) => Ok(result),
        Prepared::Snapshot(snapshot) => Ok(serde_json::to_value(write(
            path,
            mode,
            &snapshot,
            snapshot.captured_at,
        )?)?),
    }
}
pub(crate) fn run() -> i32 {
    let args: Vec<_> = env::args_os().skip(2).collect();
    let positive = |arg: &std::ffi::OsStr| {
        arg.to_str()?
            .parse::<i64>()
            .ok()
            .filter(|n| (1..=MAX_SAFE).contains(n))
    };
    if let [path, mode, aid, expected] = args.as_slice()
        && let Some(mode) = mode.to_str().and_then(Mode::parse)
        && let (Some(aid), Some(expected)) = (positive(aid), positive(expected))
        && let Some(expected) = tarkov_profile_parser::profile_updated_at(&json!(expected))
    {
        return match publish(Path::new(path), mode, aid, expected) {
            Ok(result) => {
                println!("{result}");
                0
            }
            Err(error) => {
                eprintln!("public player publication: {error}");
                if error.downcast_ref::<rusqlite::Error>().is_some_and(|e| {
                    matches!(
                        e.sqlite_error_code(),
                        Some(
                            rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked
                        )
                    )
                }) {
                    75
                } else {
                    1
                }
            }
        };
    }
    eprintln!(
        "usage: tarkov-backend publish-public-profile PLAYERS_PATH regular|pve AID EXPECTED_VERSION < source.json"
    );
    2
}
