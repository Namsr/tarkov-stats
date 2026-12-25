use crate::{
    progression_timeline::stats_json,
    snapshot_normalization::{Mode, normalize_one},
};
use base64::{Engine, engine::general_purpose::STANDARD};
use chrono::{DateTime, Utc};
use flate2::{Compression, write::GzEncoder};
use rusqlite::{Connection, OpenFlags, OptionalExtension, TransactionBehavior, params};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::{
    env,
    io::{Read, Write},
    path::Path,
    time::Duration,
};

const MAX_JSON: usize = 8 * 1024 * 1024;
const MAX_SAFE: i64 = 9_007_199_254_740_991;
const CUMULATIVE: [&str; 12] = [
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
    "achievementsCount",
];
const REQUIRED: [&str; 7] = [
    "experience",
    "pmcRaids",
    "scavRaids",
    "pmcSurvived",
    "pmcDeaths",
    "pmcKills",
    "killedPmc",
];
const LATEST: &str =
    "SELECT id,upstream_updated_at,series_id,stats_json,achievements FROM progression_snapshots
    WHERE mode=?1 AND cycle_id='persistent' AND aid=?2 ORDER BY upstream_updated_at DESC LIMIT 1";
const INSERT:&str="INSERT INTO progression_snapshots (
    mode,cycle_id,aid,profile_updated_at,upstream_updated_at,captured_at,local_date,series_id,
    nickname,side,prestige,level,experience,hours,total_raids,pmc_raids,scav_raids,survived,
    deaths,pmc_deaths,total_kills,killed_pmc,run_through,longest_win_streak,achv_count,achievements,stats_json
) VALUES (?1,'persistent',?2,?3,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,
          ?17,?18,?19,?20,?21,?22,?23,?24,?25)";

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Input {
    pub(crate) aid: i64,
    pub(crate) stats: Map<String, Value>,
    pub(crate) achievement_ids: Vec<String>,
    pub(crate) upstream_updated_at: i64,
    pub(crate) captured_at: i64,
}
struct Previous {
    id: i64,
    version: i64,
    series: i64,
    stats: Option<Map<String, Value>>,
}
fn offsets_ok(stats: &Map<String, Value>) -> bool {
    CUMULATIVE
        .iter()
        .chain(["pmcSurvived", "pmcKills"].iter())
        .all(|key| {
            stats.get(*key).is_none_or(|value| {
                value.is_null() || value.as_f64().is_some_and(|n| n.is_finite() && n >= 0.0)
            })
        })
}
pub(crate) fn checked_input(input: &Input) -> bool {
    [input.aid, input.upstream_updated_at, input.captured_at]
        .iter()
        .all(|n| (1..=MAX_SAFE).contains(n))
        && offsets_ok(&input.stats)
        && REQUIRED
            .iter()
            .all(|key| input.stats.get(*key).and_then(Value::as_f64).is_some())
        && !input.stats.contains_key("__tarkovstats_storage")
        && !input.stats.contains_key("__tarkovstats_arena_history")
}
pub(crate) fn packed(
    input: &Map<String, Value>,
    compress: bool,
) -> std::result::Result<String, Box<dyn std::error::Error>> {
    let plain = serde_json::to_string(input)?;
    if !compress || plain.len() < 256 || plain.len() > MAX_JSON {
        return Ok(plain);
    }
    let mut gzip = GzEncoder::new(Vec::new(), Compression::new(6));
    gzip.write_all(plain.as_bytes())?;
    let data = STANDARD.encode(gzip.finish()?);
    let mut projected = Map::new();
    projected.insert(
        "__tarkovstats_storage".into(),
        json!({
            "magic":"tarkovstats-json","version":1,"codec":"gzip-base64",
            "sha256":format!("{:x}",Sha256::digest(plain.as_bytes())), "data":data,
        }),
    );
    for key in stats_json::PROJECTION_KEYS {
        if let Some(value) = input.get(*key) {
            projected.insert((*key).into(), value.clone());
        }
    }
    let encoded = serde_json::to_string(&projected)?;
    Ok(if encoded.len() + 64 <= plain.len() {
        encoded
    } else {
        plain
    })
}
fn prior(db: &Connection, mode: &str, aid: i64) -> rusqlite::Result<Option<Previous>> {
    db.query_row(LATEST, params![mode, aid], |r| {
        let valid_achievements = r
            .get_ref(4)?
            .as_str()
            .ok()
            .and_then(|raw| serde_json::from_str::<Vec<String>>(raw).ok())
            .is_some();
        let stats = r
            .get_ref(3)?
            .as_str()
            .ok()
            .and_then(stats_json::decode)
            .filter(|value| valid_achievements && offsets_ok(value));
        Ok(Previous {
            id: r.get(0)?,
            version: r.get(1)?,
            series: r.get(2)?,
            stats,
        })
    })
    .optional()
}
fn num(stats: &Map<String, Value>, key: &str) -> f64 {
    stats.get(key).and_then(Value::as_f64).unwrap_or(0.0)
}
fn parser_version(stats: &Map<String, Value>) -> f64 {
    match stats.get("pvpStatsParserVersion") {
        Some(Value::String(value)) => crate::arena::number(value).unwrap_or(0.0),
        Some(Value::Bool(value)) => f64::from(u8::from(*value)),
        _ => num(stats, "pvpStatsParserVersion"),
    }
}
fn report(
    inserted: bool,
    status: &str,
    previous: Option<i64>,
    version: i64,
    changes: Option<Map<String, Value>>,
    reset: Vec<&str>,
) -> Value {
    let delta=changes.map(|changes|json!({"elapsedMs":version-previous.expect("previous exists for a delta"),"changes":changes}));
    json!({"inserted":inserted,"status":status,"previousUpdatedAt":previous,"currentUpdatedAt":version,
        "delta":delta,"resetFields":reset})
}
fn record(
    db: &Connection,
    mode: Mode,
    input: &Input,
    data: &str,
    achievements: &str,
) -> rusqlite::Result<Value> {
    let prev = prior(db, mode.as_str(), input.aid)?;
    let old_version = prev.as_ref().map(|old| old.version);
    if let Some(previous) = &prev {
        if input.upstream_updated_at < previous.version {
            return Ok(report(
                false,
                "stale",
                old_version,
                input.upstream_updated_at,
                None,
                vec![],
            ));
        }
        if input.upstream_updated_at == previous.version {
            // A real nickname in a repeat of this exact version can complete
            // an older nullable snapshot, without rewriting historical names.
            if let Some(name) = input
                .stats
                .get("nickname")
                .and_then(Value::as_str)
                .filter(|name| crate::nickname_history::valid_name(name))
            {
                db.execute(
                    "UPDATE progression_snapshots SET nickname=?2 WHERE id=?1 AND nickname IS NULL",
                    params![previous.id, name],
                )?;
            }
            let update = || {
                // A higher parser generation can correct static values for this
                // exact observation. Keep prior scalars when no new value is supplied.
                let value = |key| input.stats.get(key).and_then(Value::as_f64);
                db.execute(
                    "UPDATE progression_snapshots SET stats_json=?2,achievements=?3,captured_at=?4,
                    level=COALESCE(?5,level),prestige=COALESCE(?6,prestige),
                    longest_win_streak=COALESCE(?7,longest_win_streak) WHERE id=?1",
                    params![
                        previous.id,
                        data,
                        achievements,
                        input.captured_at,
                        value("level"),
                        value("prestige"),
                        value("longestWinStreak")
                    ],
                )
            };
            if let Some(stats) = &previous.stats {
                let present=db.query_row("SELECT 1 FROM player_profiles WHERE mode=?1 AND cycle_id='persistent' AND aid=?2",
                    params![mode.as_str(),input.aid],|row|row.get::<_,i64>(0)).optional()?.is_some();
                if !present {
                    normalize_one(db, mode, input.aid)?;
                }
                if parser_version(&input.stats) > parser_version(stats) {
                    update()?;
                }
            } else {
                update()?;
                normalize_one(db, mode, input.aid)?;
            }
            return Ok(report(
                false,
                "duplicate",
                old_version,
                input.upstream_updated_at,
                None,
                vec![],
            ));
        }
    }
    let mut reset_fields = vec![];
    let changes = prev.as_ref().and_then(|old| old.stats.as_ref()).map(|old| {
        let mut delta = Map::new();
        for key in CUMULATIVE {
            let difference = num(&input.stats, key) - num(old, key);
            if difference < 0.0 {
                reset_fields.push(key);
            }
            delta.insert(key.into(), json!(difference));
        }
        delta
    });
    let reset = reset_fields.contains(&"experience") && reset_fields.contains(&"pmcRaids");
    let status = if changes.is_some() {
        if reset {
            "reset"
        } else if reset_fields.is_empty() {
            "progression"
        } else {
            "schema_anomaly"
        }
    } else if prev.is_some() {
        "schema_anomaly"
    } else {
        "baseline"
    };
    let series = prev.as_ref().map_or(1, |old| {
        old.series
            .saturating_add(i64::from(reset || old.stats.is_none()))
    });
    let utc = DateTime::<Utc>::from_timestamp_millis(input.upstream_updated_at)
        .ok_or(rusqlite::Error::InvalidQuery)?
        .format("%Y-%m-%d")
        .to_string();
    let string = |key| input.stats.get(key).and_then(Value::as_str);
    let value = |key| input.stats.get(key).and_then(Value::as_f64);
    db.execute(
        INSERT,
        params![
            mode.as_str(),
            input.aid,
            input.upstream_updated_at,
            input.captured_at,
            utc,
            series,
            string("nickname").filter(|name| crate::nickname_history::valid_name(name)),
            string("side"),
            value("prestige"),
            value("level"),
            value("experience"),
            value("hoursPlayed"),
            value("totalRaids"),
            value("pmcRaids"),
            value("scavRaids"),
            value("survivedRaids"),
            value("deaths"),
            value("pmcDeaths"),
            value("totalKills"),
            value("killedPmc"),
            value("runThrough"),
            value("longestWinStreak"),
            value("achievementsCount"),
            achievements,
            data
        ],
    )?;
    normalize_one(db, mode, input.aid)?;
    Ok(report(
        true,
        status,
        old_version,
        input.upstream_updated_at,
        if reset_fields.is_empty() {
            changes
        } else {
            None
        },
        reset_fields,
    ))
}
pub(crate) fn run_input(
    path: &Path,
    mode: Mode,
    input: &Input,
) -> std::result::Result<Value, Box<dyn std::error::Error>> {
    if !checked_input(input) {
        return Err("invalid normalized snapshot input".into());
    }
    let data = packed(
        &input.stats,
        env::var("STORAGE_JSON_COMPRESSION").as_deref() == Ok("true"),
    )?;
    let achievements = serde_json::to_string(&input.achievement_ids)?;
    let mut db = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    db.busy_timeout(Duration::from_millis(250))?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let response = record(&tx, mode, input, &data, &achievements)?;
    tx.commit()?;
    Ok(response)
}
fn parse_stdin() -> std::result::Result<Input, Box<dyn std::error::Error>> {
    let mut bytes = Vec::new();
    std::io::stdin()
        .lock()
        .take((MAX_JSON + 1) as u64)
        .read_to_end(&mut bytes)?;
    if bytes.len() > MAX_JSON {
        return Err("normalized snapshot input too large".into());
    }
    serde_json::from_slice(&bytes).map_err(|error| {
        format!(
            "invalid normalized snapshot JSON at line {} column {}",
            error.line(),
            error.column()
        )
        .into()
    })
}
pub(crate) fn run() -> i32 {
    let args: Vec<_> = env::args_os().skip(2).collect();
    if let [path, mode] = args.as_slice()
        && let Some(mode) = mode.to_str().and_then(Mode::parse)
    {
        return match parse_stdin().and_then(|input| run_input(Path::new(path), mode, &input)) {
            Ok(result) => {
                println!("{result}");
                0
            }
            Err(error) => {
                // Decode failures contain the error kind and location, not the
                // raw submitted object. Domain/DB errors do not fall back to JS.
                eprintln!("persistent profile snapshot failed: {error}");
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
    eprintln!("usage: tarkov-backend capture-persistent-snapshot PATH regular|pve < snapshot.json");
    2
}
