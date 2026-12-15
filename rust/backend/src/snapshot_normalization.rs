use crate::{arena, progression_timeline::stats_json};
use chrono::{DateTime, Utc};
use rusqlite::{Connection, OpenFlags, TransactionBehavior, params};
use serde::Serialize;
use serde_json::Value;
use std::{env, path::Path, time::Duration};

const KEYS: [&str; 7] = [
    "experience",
    "pmcRaids",
    "scavRaids",
    "pmcSurvived",
    "pmcDeaths",
    "pmcKills",
    "killedPmc",
];
const MOSCOW: i64 = 3 * 60 * 60 * 1000;
const DAY: f64 = 86_400_000.0;
const HISTORY:&str="SELECT id,profile_updated_at,upstream_updated_at,captured_at,nickname,stats_json
    FROM progression_snapshots WHERE mode=?1 AND cycle_id='persistent' AND aid=?2 ORDER BY profile_updated_at,id";
const UPDATE:&str="UPDATE progression_snapshots SET profile_updated_at=?1,upstream_updated_at=?1,local_date=?2,series_id=?3,
    experience=?4,pmc_raids=?5,scav_raids=?6,pmc_survived=?7,pmc_deaths=?8,pmc_kills=?9,killed_pmc=?10 WHERE id=?11
    AND (profile_updated_at,upstream_updated_at,local_date,series_id,experience,pmc_raids,scav_raids,pmc_survived,
         pmc_deaths,pmc_kills,killed_pmc) IS NOT (?1,?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)";
const INTERVAL:&str="INSERT INTO progression_intervals (
  mode,cycle_id,aid,from_snapshot_id,to_snapshot_id,ended_at,local_date,elapsed_days,status,
  experience,pmc_raids,scav_raids,pmc_survived,pmc_deaths,pmc_kills,killed_pmc,confidence,score_version
) VALUES (?1,'persistent',?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,1)
  ON CONFLICT(mode,cycle_id,aid,from_snapshot_id,to_snapshot_id) DO UPDATE SET
  ended_at=excluded.ended_at,local_date=excluded.local_date,elapsed_days=excluded.elapsed_days,status=excluded.status,
  experience=excluded.experience,pmc_raids=excluded.pmc_raids,scav_raids=excluded.scav_raids,
  pmc_survived=excluded.pmc_survived,pmc_deaths=excluded.pmc_deaths,pmc_kills=excluded.pmc_kills,
  killed_pmc=excluded.killed_pmc,confidence=excluded.confidence,score_version=1
  WHERE (ended_at,local_date,elapsed_days,status,experience,pmc_raids,scav_raids,pmc_survived,
  pmc_deaths,pmc_kills,killed_pmc,confidence,score_version)
  IS NOT (excluded.ended_at,excluded.local_date,excluded.elapsed_days,excluded.status,excluded.experience,
  excluded.pmc_raids,excluded.scav_raids,excluded.pmc_survived,excluded.pmc_deaths,excluded.pmc_kills,
  excluded.killed_pmc,excluded.confidence,1)";
const PROFILE:&str="INSERT INTO player_profiles (
  mode,cycle_id,aid,nickname,profile_updated_at,last_access_at,lifetime_pvp_hours,
  experience,pmc_raids,scav_raids,pmc_survived,pmc_deaths,pmc_kills,killed_pmc,
  first_seen_at,last_seen_at,snapshot_count,progression_eligible,confirmed_banned
) VALUES (?1,'persistent',?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,
  ?14,?5,?15,?16,EXISTS(SELECT 1 FROM excluded_players WHERE aid=?2))
ON CONFLICT(mode,cycle_id,aid) DO UPDATE SET nickname=excluded.nickname,
  profile_updated_at=excluded.profile_updated_at,last_access_at=excluded.last_access_at,
  lifetime_pvp_hours=excluded.lifetime_pvp_hours,experience=excluded.experience,pmc_raids=excluded.pmc_raids,
  scav_raids=excluded.scav_raids,pmc_survived=excluded.pmc_survived,pmc_deaths=excluded.pmc_deaths,
  pmc_kills=excluded.pmc_kills,killed_pmc=excluded.killed_pmc,
  first_seen_at=excluded.first_seen_at,last_seen_at=excluded.last_seen_at,snapshot_count=excluded.snapshot_count,
  progression_eligible=excluded.progression_eligible,
  confirmed_banned=MAX(player_profiles.confirmed_banned,excluded.confirmed_banned)
WHERE (nickname,profile_updated_at,last_access_at,lifetime_pvp_hours,experience,pmc_raids,
  scav_raids,pmc_survived,pmc_deaths,pmc_kills,killed_pmc,first_seen_at,last_seen_at,snapshot_count,
  progression_eligible,confirmed_banned)
IS NOT (excluded.nickname,excluded.profile_updated_at,excluded.last_access_at,excluded.lifetime_pvp_hours,
  excluded.experience,excluded.pmc_raids,excluded.scav_raids,excluded.pmc_survived,excluded.pmc_deaths,
  excluded.pmc_kills,excluded.killed_pmc,excluded.first_seen_at,excluded.last_seen_at,
  excluded.snapshot_count,excluded.progression_eligible,MAX(player_profiles.confirmed_banned,excluded.confirmed_banned))";
pub(crate) const NORMALIZATION_VERSION: i64 = 1;
const REVISION:&str="INSERT INTO progression_normalizations(mode,cycle_id,aid,revision,version)
  VALUES (?1,'persistent',?2,COALESCE((SELECT revision FROM progression_personal_revisions
  WHERE mode=?1 AND cycle_id='persistent' AND aid=?2),0),?3)
  ON CONFLICT(mode,cycle_id,aid) DO UPDATE SET revision=excluded.revision,version=excluded.version
  WHERE progression_normalizations.revision!=excluded.revision OR progression_normalizations.version!=excluded.version";

#[derive(Clone, Copy)]
pub(crate) enum Mode {
    Regular,
    Pve,
}
impl Mode {
    pub(crate) fn parse(value: &str) -> Option<Self> {
        match value {
            "regular" => Some(Self::Regular),
            "pve" => Some(Self::Pve),
            _ => None,
        }
    }
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Regular => "regular",
            Self::Pve => "pve",
        }
    }
}
#[derive(Serialize)]
pub(crate) struct Summary {
    snapshots: usize,
    intervals: usize,
}
type Counts = [f64; 7];
struct Sample {
    id: i64,
    updated: i64,
    captured: i64,
    nickname: String,
    hours: Option<f64>,
    counts: Option<Counts>,
}
impl Sample {
    fn valid(&self) -> bool {
        self.counts
            .is_some_and(|values| values.iter().all(|n| n.is_finite() && *n >= 0.0))
    }
}
fn number(value: Option<&Value>) -> f64 {
    match value {
        None => f64::NAN,
        Some(Value::Null) => 0.0,
        Some(Value::Bool(v)) => {
            if *v {
                1.0
            } else {
                0.0
            }
        }
        Some(Value::Number(v)) => v.as_f64().unwrap_or(f64::NAN),
        Some(Value::String(v)) => arena::number(v).unwrap_or(f64::NAN),
        Some(Value::Array(entries)) if entries.is_empty() => 0.0,
        Some(Value::Array(entries)) if entries.len() == 1 => match &entries[0] {
            Value::Null => 0.0,
            Value::String(_) | Value::Number(_) | Value::Array(_) => number(entries.first()),
            _ => f64::NAN,
        },
        _ => f64::NAN,
    }
}
fn local_date(time: i64) -> rusqlite::Result<String> {
    time.checked_add(MOSCOW)
        .and_then(DateTime::<Utc>::from_timestamp_millis)
        .map(|at| at.format("%Y-%m-%d").to_string())
        .ok_or(rusqlite::Error::InvalidQuery)
}
fn history(db: &Connection, mode: &str, aid: i64) -> rusqlite::Result<Vec<Sample>> {
    let mut statement = db.prepare(HISTORY)?;
    statement
        .query_map(params![mode, aid], |r| {
            let column = r.get::<_, Option<i64>>(1)?.unwrap_or(0);
            let updated = if column == 0 { r.get(2)? } else { column };
            let raw = r.get_ref(5)?.as_str()?;
            let stats = stats_json::decode(raw);
            let counts = stats
                .as_ref()
                .map(|stats| KEYS.map(|key| number(stats.get(key))));
            let nickname = stats
                .as_ref()
                .and_then(|stats| stats.get("nickname"))
                .and_then(Value::as_str)
                .filter(|name| !name.is_empty())
                .map(str::to_owned)
                .or(r
                    .get::<_, Option<String>>(4)?
                    .filter(|name| !name.is_empty()))
                .unwrap_or_else(|| aid.to_string());
            let hours = number(stats.as_ref().and_then(|stats| stats.get("hoursPlayed")));
            Ok(Sample {
                id: r.get(0)?,
                updated,
                captured: r.get(3)?,
                nickname,
                hours: hours.is_finite().then_some(hours),
                counts,
            })
        })?
        .collect()
}
/// Rebuild one already persisted history in the caller's write transaction.
pub(crate) fn normalize_one(db: &Connection, mode: Mode, aid: i64) -> rusqlite::Result<Summary> {
    let mode = mode.as_str();
    // Decode one payload at a time and finish the read statement before any
    // writes. Only the projected counters/identity survive each iteration.
    let samples = history(db, mode, aid)?;
    let mut summary = Summary {
        snapshots: samples.len(),
        intervals: 0,
    };
    if samples.is_empty() {
        return Ok(summary);
    }
    let mut snapshot = db.prepare(UPDATE)?;
    let mut interval = db.prepare(INTERVAL)?;
    let mut series = 1;
    let mut raid_intervals = 0;
    for (i, current) in samples.iter().enumerate() {
        let date = local_date(current.updated)?;
        if let Some(previous) = i.checked_sub(1).and_then(|idx| samples.get(idx)) {
            let delta = current
                .counts
                .zip(previous.counts)
                .map_or([0.0; 7], |(after, before)| {
                    std::array::from_fn(|j| after[j] - before[j])
                });
            let negative = delta.iter().any(|n| *n < 0.0);
            let valid = current.valid() && previous.valid();
            let reset = valid && delta[0] < 0.0 && delta[1] < 0.0;
            let status = if !valid || (negative && !reset) {
                "schema_anomaly"
            } else if reset {
                "reset"
            } else {
                "valid"
            };
            if status != "valid" {
                series += 1;
            }
            if status == "valid" && delta[1] > 0.0 {
                raid_intervals += 1;
            }
            let elapsed = (current.updated as f64 - previous.updated as f64) / DAY;
            let confidence = if status == "valid" && elapsed > 0.0 {
                (1.0 / elapsed).min(1.0)
            } else {
                0.0
            };
            interval.execute(params![
                mode,
                aid,
                previous.id,
                current.id,
                current.updated,
                date,
                elapsed,
                status,
                delta[0],
                delta[1],
                delta[2],
                delta[3],
                delta[4],
                delta[5],
                delta[6],
                confidence
            ])?;
            summary.intervals += 1;
        }
        let c = current.counts.unwrap_or([0.0; 7]);
        snapshot.execute(params![
            current.updated,
            date,
            series,
            c[0],
            c[1],
            c[2],
            c[3],
            c[4],
            c[5],
            c[6],
            current.id
        ])?;
    }
    let first = &samples[0];
    let last = samples.last().expect("nonempty history");
    if let Some(c) = last.counts {
        db.execute(
            PROFILE,
            params![
                mode,
                aid,
                last.nickname,
                last.updated,
                last.captured,
                last.hours,
                c[0],
                c[1],
                c[2],
                c[3],
                c[4],
                c[5],
                c[6],
                first.captured,
                i64::try_from(samples.len()).unwrap_or(i64::MAX),
                raid_intervals >= 2
            ],
        )?;
    }
    db.execute(REVISION, params![mode, aid, NORMALIZATION_VERSION])?;
    Ok(summary)
}
fn cli(path: &Path, mode: Mode, aid: i64) -> rusqlite::Result<Summary> {
    let mut db = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    db.busy_timeout(Duration::from_millis(250))?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let result = normalize_one(&tx, mode, aid)?;
    tx.commit()?;
    Ok(result)
}
pub(crate) fn run() -> i32 {
    let args: Vec<_> = env::args_os().skip(2).collect();
    if let [path, mode, aid] = args.as_slice()
        && let Some(mode) = mode.to_str().and_then(Mode::parse)
        && let Some(aid) = aid
            .to_str()
            .and_then(|id| id.parse::<i64>().ok())
            .filter(|n| (1..=9_007_199_254_740_991).contains(n))
    {
        return match cli(Path::new(path), mode, aid) {
            Ok(summary) => {
                println!(
                    "{}",
                    serde_json::to_string(&summary).expect("integer result")
                );
                0
            }
            Err(error) => {
                eprintln!("persistent progression normalization failed: {error}");
                if matches!(
                    error.sqlite_error_code(),
                    Some(rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked)
                ) {
                    75
                } else {
                    1
                }
            }
        };
    }
    eprintln!("usage: tarkov-backend normalize-persistent-progression PATH regular|pve AID");
    2
}
