use crate::{
    config, now_ms,
    seasonal_wire::{self, Options},
};
use chrono::{DateTime, FixedOffset, Utc};
use rusqlite::{
    Connection, OpenFlags, OptionalExtension, TransactionBehavior, params, params_from_iter,
    types::Value as Sql,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{env, error::Error, io::Read, path::Path, time::Duration};

type Result<T> = std::result::Result<T, Box<dyn Error>>;
const MAX_INPUT: u64 = 8 * 1024 * 1024;
const MAX_SAFE: i64 = 9_007_199_254_740_991;
const COUNTERS: [(&str, &str); 7] = [
    ("experience", "experience"),
    ("pmc_raids", "pmcRaids"),
    ("scav_raids", "scavRaids"),
    ("pmc_survived", "pmcSurvived"),
    ("pmc_deaths", "pmcDeaths"),
    ("pmc_kills", "pmcKills"),
    ("killed_pmc", "killedPmc"),
];
const PORTRAIT: [(&str, &str); 6] = [
    ("total_raids", "totalRaids"),
    ("survived", "survivedRaids"),
    ("deaths", "deaths"),
    ("total_kills", "totalKills"),
    ("longest_win_streak", "longestWinStreak"),
    ("level", "level"),
];
const NEWER: &str = "excluded.profile_updated_at>=player_profiles.profile_updated_at";
const EXACT:&str="excluded.profile_updated_at>player_profiles.profile_updated_at OR
  (excluded.profile_updated_at=player_profiles.profile_updated_at AND
   (player_profiles.pvp_stats_version<1 OR excluded.pvp_stats_version>=player_profiles.pvp_stats_version))";
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Input {
    profile: Value,
    options: Options,
    aid: i64,
    expected_updated_at: i64,
    captured_at: Option<i64>,
}
fn integer(v: &Value) -> Sql {
    v.as_i64().map_or(Sql::Null, Sql::Integer)
}
fn nullable_text(v: &Value) -> Sql {
    v.as_str().map_or(Sql::Null, |s| Sql::Text(s.to_owned()))
}
fn serialized(v: &Value) -> Option<String> {
    (!v.is_null()).then(|| v.to_string())
}
fn upsert_profile(db: &Connection, profile: &Value, at: i64) -> Result<Option<f64>> {
    let c = &profile["counters"];
    let s = &profile["seasonalStats"];
    let cycle = profile["cycleId"]
        .as_str()
        .ok_or("missing Seasonal cycle")?;
    let aid = profile["aid"].as_i64().ok_or("missing Seasonal account")?;
    let mut values = vec![
        Sql::Text(cycle.to_owned()),
        Sql::Integer(aid),
        nullable_text(&profile["nickname"]),
        integer(&profile["profileUpdatedAt"]),
        integer(&profile["lastAccessAt"]),
        profile["lifetimePvpHours"]
            .as_f64()
            .map_or(Sql::Null, Sql::Real),
    ];
    values.extend(COUNTERS.iter().map(|(_, key)| integer(&c[key])));
    values.extend(PORTRAIT.iter().map(|(_, key)| integer(&s[key])));
    values.extend([
        integer(&c["pmcKilledPmc"]),
        integer(&profile["pvpStatsVersion"]),
        integer(&profile["pvpStatsParserVersion"]),
        integer(&profile["leaderboardActivityAt"]),
        Sql::Integer(at),
        Sql::Integer(at),
        Sql::Integer(aid),
    ]);
    let columns = COUNTERS
        .iter()
        .chain(PORTRAIT.iter())
        .map(|(column, _)| *column)
        .collect::<Vec<_>>();
    let insert_names = columns.join(",");
    let placeholders = vec!["?"; values.len() - 1].join(",");
    let cases=columns.iter().copied().chain(["nickname","pmc_killed_pmc","pvp_stats_version"]).map(|column| {
        let guard=if matches!(column,"pmc_raids"|"pmc_deaths"|"pmc_killed_pmc"|"pvp_stats_version"){EXACT}else{NEWER};
        format!("{column}=CASE WHEN {guard} THEN excluded.{column} ELSE player_profiles.{column} END")
    }).collect::<Vec<_>>().join(",");
    db.execute(&format!(
      "INSERT INTO player_profiles(mode,cycle_id,aid,nickname,profile_updated_at,last_access_at,lifetime_pvp_hours,
       {insert_names},pmc_killed_pmc,pvp_stats_version,pvp_stats_parser_version,leaderboard_activity_at,
       first_seen_at,last_seen_at,confirmed_banned)
       VALUES('seasonal',{placeholders},EXISTS(SELECT 1 FROM excluded_players WHERE aid=?))
       ON CONFLICT(mode,cycle_id,aid) DO UPDATE SET {cases},
       profile_updated_at=MAX(player_profiles.profile_updated_at,excluded.profile_updated_at),
       last_access_at=MAX(player_profiles.last_access_at,excluded.last_access_at),
       lifetime_pvp_hours=COALESCE(player_profiles.lifetime_pvp_hours,excluded.lifetime_pvp_hours),
       pvp_stats_parser_version=CASE WHEN {NEWER} THEN MAX(player_profiles.pvp_stats_parser_version,excluded.pvp_stats_parser_version)
        ELSE player_profiles.pvp_stats_parser_version END,
       leaderboard_activity_at=CASE WHEN {NEWER} THEN COALESCE(excluded.leaderboard_activity_at,player_profiles.leaderboard_activity_at)
        ELSE player_profiles.leaderboard_activity_at END,
       last_seen_at=MAX(player_profiles.last_seen_at,excluded.last_seen_at),
       confirmed_banned=CASE WHEN excluded.confirmed_banned=1 THEN 1 ELSE player_profiles.confirmed_banned END"),params_from_iter(values))?;
    let (name, hours): (String, Option<f64>) = db.query_row(
        "SELECT nickname,lifetime_pvp_hours FROM player_profiles
          WHERE mode='seasonal' AND cycle_id=?1 AND aid=?2",
        params![cycle, aid],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let (empty,reserve):(bool,bool)=db.query_row("SELECT
      NOT EXISTS(SELECT 1 FROM seasonal_player_index WHERE cycle_id=?1),
      EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='seasonal_player_index_previous')",
      [cycle],|r|Ok((r.get(0)?,r.get(1)?)))?;
    if empty && reserve {
        db.execute(
            "INSERT INTO seasonal_player_index(cycle_id,aid,nickname,nickname_lower,synced_at)
            SELECT cycle_id,aid,nickname,nickname_lower,synced_at
            FROM seasonal_player_index_previous WHERE cycle_id=?1",
            [cycle],
        )?;
    }
    crate::nickname_history::retain_index_name(
        db,
        "seasonal_player_index",
        "seasonal",
        cycle,
        aid,
        &name,
    )?;
    db.execute(
        "INSERT INTO seasonal_player_index(cycle_id,aid,nickname,nickname_lower,synced_at)
      SELECT ?1,?2,?3,?4,?5 WHERE NOT EXISTS(SELECT 1 FROM excluded_players WHERE aid=?2)
      ON CONFLICT(cycle_id,aid) DO UPDATE SET nickname=excluded.nickname,
      nickname_lower=excluded.nickname_lower,synced_at=excluded.synced_at",
        params![cycle, aid, name, config::trim(&name).to_lowercase(), at],
    )?;
    Ok(hours)
}
struct Previous {
    id: i64,
    version: i64,
    series: i64,
    counters: [i64; 8],
}
fn snapshot(db: &Connection, profile: &Value, at: i64) -> Result<(&'static str, bool)> {
    let cycle = profile["cycleId"]
        .as_str()
        .ok_or("missing Seasonal cycle")?;
    let aid = profile["aid"].as_i64().ok_or("missing Seasonal account")?;
    let version = profile["profileUpdatedAt"]
        .as_i64()
        .ok_or("missing Seasonal profile version")?;
    let c = &profile["counters"];
    let s = &profile["seasonalStats"];
    let cols = COUNTERS.map(|(a, _)| a).join(",");
    let before = db
        .query_row(
            &format!(
                "SELECT id,profile_updated_at,series_id,{cols},
        CASE WHEN json_valid(stats_json) THEN json_extract(stats_json,'$.pmcKilledPmc') END
        FROM progression_snapshots WHERE mode='seasonal' AND cycle_id=?1 AND aid=?2
        ORDER BY profile_updated_at DESC LIMIT 1"
            ),
            params![cycle, aid],
            |r| {
                Ok(Previous {
                    id: r.get(0)?,
                    version: r.get(1)?,
                    series: r.get(2)?,
                    counters: [
                        r.get(3)?,
                        r.get(4)?,
                        r.get(5)?,
                        r.get(6)?,
                        r.get(7)?,
                        r.get(8)?,
                        r.get(9)?,
                        r.get::<_, Option<i64>>(10)?.unwrap_or_default(),
                    ],
                })
            },
        )
        .optional()?;
    if before.as_ref().is_some_and(|p| p.version > version) {
        return Ok(("stale", false));
    }
    #[derive(Serialize)]
    #[serde(rename_all = "camelCase")]
    struct Stored<'a> {
        pmc_killed_pmc: &'a Value,
        pvp_stats_known: bool,
        pvp_stats_version: &'a Value,
        pvp_stats_parser_version: &'a Value,
        leaderboard_activity_at: &'a Value,
        #[serde(skip_serializing_if = "Option::is_none")]
        selected_seasonal_perk_ids: Option<&'a Value>,
    }
    // Preserve the existing JSON key order so a duplicate capture on a
    // TypeScript database does not spuriously invalidate personal history.
    let stats_json = serde_json::to_string(&Stored {
        pmc_killed_pmc: &c["pmcKilledPmc"],
        pvp_stats_known: !c["pmcKilledPmc"].is_null(),
        pvp_stats_version: &profile["pvpStatsVersion"],
        pvp_stats_parser_version: &profile["pvpStatsParserVersion"],
        leaderboard_activity_at: &profile["leaderboardActivityAt"],
        selected_seasonal_perk_ids: profile.get("selectedSeasonalPerkIds"),
    })?;
    let get = |s: &str| profile[s].as_str();
    // Nickname is part of the actual profile version, not inferred from a
    // later directory. A repeat may fill a missing exact-version field, but
    // must not rewrite a previously observed historical nickname.
    let nickname = get("nickname").filter(|name| crate::nickname_history::valid_name(name));
    let achievements = serialized(&profile["seasonalAchievements"]);
    let common = serialized(&profile["commonSkills"]);
    let mastery = serialized(&profile["weaponMastery"]);
    let ach_count = s["achievementsCount"].as_i64();
    if let Some(previous) = before.as_ref().filter(|p| p.version == version) {
        // The offline compacting tool can leave v1 envelopes with an
        // unprojected selectedSeasonalPerkIds array. Read only an exceptional
        // bounded envelope; refuse a corrupt one instead of discarding history.
        let stored_envelope: Option<String> = db.query_row(
            "SELECT CASE WHEN json_valid(stats_json) THEN CASE WHEN json_type(stats_json,'$.__tarkovstats_storage')='object'
             THEN CASE WHEN length(CAST(stats_json AS BLOB))<=12582912 THEN stats_json ELSE '' END END END
             FROM progression_snapshots WHERE id=?1",
            [previous.id], |r|r.get(0),
        )?;
        let decoded = stored_envelope
            .as_deref()
            .map(|raw| {
                crate::progression_timeline::stats_json::decode(raw)
                    .ok_or("Invalid Seasonal metadata envelope")
                    .and_then(|stats| {
                        serde_json::to_string(&stats).map_err(|_| "Invalid Seasonal metadata")
                    })
            })
            .transpose()?;
        db.execute("UPDATE progression_snapshots SET nickname=COALESCE(nickname,?16),side=COALESCE(?2,side),
          total_raids=?3,survived=?4,deaths=?5,total_kills=?6,run_through=?7,level=?8,prestige=?9,longest_win_streak=?10,
          achv_count=COALESCE(?11,achv_count),achievements=COALESCE(?12,achievements),
          common_skills=COALESCE(?13,common_skills),weapon_mastery=COALESCE(?14,weapon_mastery),
          stats_json=CASE WHEN coalesce(json_extract(?15,'$.pvpStatsVersion'),0)>=
           coalesce(json_extract(coalesce(?17,stats_json),'$.pvpStatsVersion'),0) THEN
           CASE WHEN json_type(?15,'$.selectedSeasonalPerkIds') IS NULL
             AND json_type(coalesce(?17,stats_json),'$.selectedSeasonalPerkIds')='array'
             THEN json_set(?15,'$.selectedSeasonalPerkIds',json_extract(coalesce(?17,stats_json),'$.selectedSeasonalPerkIds'))
             ELSE ?15 END ELSE CASE WHEN json_type(coalesce(?17,stats_json),'$.selectedSeasonalPerkIds') IS NULL
             AND json_type(?15,'$.selectedSeasonalPerkIds')='array'
             THEN json_set(coalesce(?17,stats_json),'$.selectedSeasonalPerkIds',json_extract(?15,'$.selectedSeasonalPerkIds'))
             ELSE stats_json END END
          WHERE id=?1",params![previous.id,get("side"),integer(&s["totalRaids"]),integer(&s["survivedRaids"]),
          integer(&s["deaths"]),integer(&s["totalKills"]),integer(&s["runThrough"]),integer(&s["level"]),integer(&s["prestige"]),
          integer(&s["longestWinStreak"]),ach_count,achievements,common,mastery,stats_json,nickname,decoded])?;
        return Ok(("duplicate", false));
    }
    let date = DateTime::<Utc>::from_timestamp_millis(version)
        .ok_or("Seasonal timestamp outside calendar")?
        .with_timezone(&FixedOffset::east_opt(3 * 3600).expect("current Moscow offset"))
        .format("%Y-%m-%d")
        .to_string();
    let delta = before.as_ref().map(|p| {
        std::array::from_fn::<_, 8, _>(|i| {
            let key = COUNTERS.get(i).map_or("pmcKilledPmc", |(_, key)| key);
            c[key].as_i64().unwrap_or_default() - p.counters[i]
        })
    });
    let anomaly = delta.is_some_and(|d| d.iter().any(|i| *i < 0));
    let interval_status = if !anomaly {
        "valid"
    } else if delta.is_some_and(|d| d[0] < 0 && d[1] < 0) {
        "reset"
    } else {
        "schema_anomaly"
    };
    let series = before
        .as_ref()
        .map_or(1, |old| old.series + i64::from(anomaly));
    db.execute("INSERT INTO progression_snapshots(mode,cycle_id,aid,profile_updated_at,upstream_updated_at,
       captured_at,local_date,series_id,side,experience,total_raids,pmc_raids,scav_raids,survived,pmc_survived,
       deaths,pmc_deaths,pmc_kills,total_kills,killed_pmc,run_through,level,prestige,longest_win_streak,
       achv_count,achievements,common_skills,weapon_mastery,stats_json,nickname)
       VALUES('seasonal',?1,?2,?3,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,?19,?20,?21,?22,?23,?24,?25,?26,?27,?28)",
       params![cycle,aid,version,at,date,series,get("side"),integer(&c["experience"]),integer(&s["totalRaids"]),
          integer(&c["pmcRaids"]),integer(&c["scavRaids"]),integer(&s["survivedRaids"]),integer(&c["pmcSurvived"]),
          integer(&s["deaths"]),integer(&c["pmcDeaths"]),integer(&c["pmcKills"]),integer(&s["totalKills"]),
          integer(&c["killedPmc"]),integer(&s["runThrough"]),integer(&s["level"]),integer(&s["prestige"]),integer(&s["longestWinStreak"]),
          ach_count,achievements,common,mastery,stats_json,nickname])?;
    let current = db.last_insert_rowid();
    if let (Some(p), Some(d)) = (before.as_ref(), delta) {
        let days = (version - p.version) as f64 / 86_400_000.0;
        let confidence = if anomaly { 0.0 } else { (1.0 / days).min(1.0) };
        db.execute("INSERT INTO progression_intervals(mode,cycle_id,aid,from_snapshot_id,to_snapshot_id,ended_at,
           local_date,elapsed_days,status,experience,pmc_raids,scav_raids,pmc_survived,pmc_deaths,pmc_kills,killed_pmc,confidence,score_version)
           VALUES('seasonal',?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,1)",
           params![cycle,aid,p.id,current,version,date,days,interval_status,d[0],d[1],d[2],d[3],d[4],d[5],d[6],confidence])?;
    }
    db.execute("UPDATE player_profiles SET snapshot_count=snapshot_count+1 WHERE mode='seasonal' AND cycle_id=?1 AND aid=?2",params![cycle,aid])?;
    Ok((
        if before.is_none() {
            "baseline"
        } else if anomaly {
            interval_status
        } else {
            "progression"
        },
        true,
    ))
}
fn execute(path: &Path) -> Result<Value> {
    let mut data = Vec::new();
    std::io::stdin()
        .lock()
        .take(MAX_INPUT + 1)
        .read_to_end(&mut data)?;
    if data.len() as u64 > MAX_INPUT {
        return Err("Seasonal profile exceeds input limit".into());
    }
    let Input {
        profile,
        options,
        aid,
        expected_updated_at,
        captured_at,
    } = serde_json::from_slice(&data)?;
    let at = captured_at.unwrap_or_else(now_ms);
    store(path, &profile, &options, aid, expected_updated_at, at, None)
}
type Fence<'a> = &'a dyn Fn(&Connection) -> Result<()>;
pub(crate) struct Lifecycle<'a> {
    pub(crate) fence: Option<Fence<'a>>,
    pub(crate) finish: Option<Fence<'a>>,
    pub(crate) hours: Option<f64>,
}
pub(crate) fn store(
    path: &Path,
    profile: &Value,
    options: &Options,
    aid: i64,
    expected_updated_at: i64,
    at: i64,
    lifecycle: Option<Lifecycle<'_>>,
) -> Result<Value> {
    if [aid, expected_updated_at, at]
        .iter()
        .any(|v| !(1..=MAX_SAFE).contains(v))
    {
        return Err("invalid Seasonal capture identifiers".into());
    }
    let profile = match seasonal_wire::parse(profile, options) {
        Ok(result) => result["profile"].clone(),
        Err((code, message)) => return Ok(json!({"ok":false,"code":code,"message":message})),
    };
    if profile["aid"] != aid {
        return Ok(json!({"ok":false,"code":"account_mismatch"}));
    }
    let version = profile["profileUpdatedAt"]
        .as_i64()
        .ok_or("missing Seasonal version")?;
    if version < expected_updated_at {
        return Ok(json!({"ok":false,"code":"version_mismatch","profileUpdatedAt":version}));
    }
    let mut db = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    db.busy_timeout(Duration::from_millis(250))?;
    db.pragma_update(None, "foreign_keys", true)?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if let Some(fence) = lifecycle.as_ref().and_then(|lc| lc.fence) {
        fence(&tx)?;
    }
    let configured = tx
        .query_row(
            "SELECT starts_at,ends_at FROM season_cycles WHERE mode='seasonal' AND cycle_id=?1",
            [profile["cycleId"]
                .as_str()
                .ok_or("missing Seasonal cycle")?],
            |r| Ok((r.get::<_, i64>(0)?, r.get::<_, Option<i64>>(1)?)),
        )
        .optional()?;
    match configured {
        None => return Ok(json!({"ok":false,"code":"cycle_unavailable"})),
        Some(bounds) if bounds != options.bounds() => {
            return Ok(json!({"ok":false,"code":"cycle_changed"}));
        }
        _ => {}
    }
    let cycle = profile["cycleId"]
        .as_str()
        .ok_or("missing Seasonal cycle")?;
    let old_name = crate::nickname_history::previous_profile(&tx, "seasonal", cycle, aid)?;
    let mut lifetime = upsert_profile(&tx, &profile, at)?;
    let accepted_name: String = tx.query_row(
        "SELECT nickname FROM player_profiles WHERE mode='seasonal' AND cycle_id=?1 AND aid=?2",
        params![cycle, aid],
        |r| r.get(0),
    )?;
    crate::nickname_history::retain_profile_name(
        &tx,
        "seasonal",
        cycle,
        aid,
        old_name,
        &accepted_name,
    )?;
    let (status, inserted) = snapshot(&tx, &profile, at)?;
    if let Some(lifecycle) = lifecycle {
        let cycle = profile["cycleId"]
            .as_str()
            .ok_or("missing Seasonal cycle")?;
        let name = profile["nickname"]
            .as_str()
            .ok_or("missing Seasonal nickname")?;
        crate::seasonal_lifecycle::record(&tx, cycle, aid, name, lifecycle.hours, inserted, at)?;
        lifetime = tx.query_row(
            "SELECT lifetime_pvp_hours FROM player_profiles
            WHERE mode='seasonal' AND cycle_id=?1 AND aid=?2",
            params![cycle, aid],
            |r| r.get(0),
        )?;
        if let Some(finish) = lifecycle.finish {
            finish(&tx)?;
        }
    }
    tx.commit()?;
    Ok(
        json!({"ok":true,"state":if inserted{"updated"}else{status},"profileUpdatedAt":version,
      "lifetimePvpHours":lifetime,"capture":{"inserted":inserted,"status":status}}),
    )
}
pub(crate) fn repair_initial(path: &Path, cycle: &str, aid: i64, at: i64) -> Result<Option<Value>> {
    let mut db = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    db.busy_timeout(Duration::from_millis(250))?;
    db.pragma_update(None, "foreign_keys", true)?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let Some(profile) = crate::seasonal_reader::read(&tx, cycle, aid)?
        .filter(|profile| profile["snapshotCount"].as_i64() == Some(0))
    else {
        return Ok(None);
    };
    let (status, inserted) = snapshot(&tx, &profile, at)?;
    tx.commit()?;
    Ok(Some(json!({"inserted":inserted,"status":status})))
}
pub(crate) fn run() -> i32 {
    let args = env::args_os().skip(2).collect::<Vec<_>>();
    let [path] = args.as_slice() else {
        eprintln!("usage: tarkov-backend capture-seasonal-profile PROGRESSION < envelope.json");
        return 2;
    };
    match execute(Path::new(path)) {
        Ok(result) => {
            crate::log_json(&result);
            0
        }
        Err(e) => {
            eprintln!("Seasonal capture failed: {e}");
            if e.downcast_ref::<rusqlite::Error>()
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
