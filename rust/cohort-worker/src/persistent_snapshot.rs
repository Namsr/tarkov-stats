use crate::{Databases, Input, Job, stats_json};
use rusqlite::{OptionalExtension, params};
use serde_json::{Value, json};

const COUNTERS: &[&str] = &[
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
    "pmcSurvived",
    "pmcKills",
];

fn valid_counters(stats: &serde_json::Map<String, Value>) -> bool {
    COUNTERS.iter().all(|key| {
        stats.get(*key).is_none_or(|value| {
            value.is_null() || value.as_f64().is_some_and(|n| n.is_finite() && n >= 0.0)
        })
    })
}

pub(super) fn stored_pvp(databases: &mut Databases, args: &[Value]) -> Result<Value, String> {
    let [aid] = args else {
        return Err("Expected one account ID".into());
    };
    let aid = aid
        .as_i64()
        .filter(|aid| (1..=9_007_199_254_740_991).contains(aid))
        .ok_or("Invalid account ID")?;
    let db = databases.progression_raw()?;
    // A real miss is the only null response. Keep recovery bounded and do
    // not let invalid history or resource limits trigger a new upstream read.
    let mut statement = db
        .prepare_cached(
            "SELECT id, upstream_updated_at, captured_at, series_id,
          CASE WHEN length(CAST(stats_json AS BLOB)) <= 12582912 THEN stats_json END,
          CASE WHEN length(CAST(achievements AS BLOB)) <= 262144 THEN achievements END
         FROM progression_snapshots INDEXED BY idx_progression_snapshots_identity_time
         WHERE mode='regular' AND cycle_id='persistent' AND aid=?1
         ORDER BY profile_updated_at DESC LIMIT 8",
        )
        .map_err(|error| error.to_string())?;
    let mut rows = statement
        .query(params![aid])
        .map_err(|error| error.to_string())?;
    let mut found = false;
    while let Some(row) = rows.next().map_err(|error| error.to_string())? {
        found = true;
        let number = |n: usize| row.get::<_, i64>(n).map_err(|error| error.to_string());
        let text = |n: usize| {
            row.get_ref(n)
                .ok()
                .and_then(|v| v.as_str().ok())
                .ok_or("Stored PvP field missing or too large")
        };
        let Some(stats) = stats_json::decode(text(4)?).filter(valid_counters) else {
            continue;
        };
        let Ok(achievement_ids) = serde_json::from_str::<Vec<String>>(text(5)?) else {
            continue;
        };
        let result = json!({"id":number(0)?, "mode":"regular", "aid":aid,
            "upstreamUpdatedAt":number(1)?, "capturedAt":number(2)?, "seriesId":number(3)?,
            "stats":stats, "achievementIds":achievement_ids});
        if !serde_json::to_vec(&result).is_ok_and(|bytes| bytes.len() <= 9 * 1024 * 1024) {
            return Err("Stored PvP snapshot exceeds the reply limit".into());
        }
        return Ok(result);
    }
    if found {
        Err("No valid recent PvP snapshot".into())
    } else {
        Ok(Value::Null)
    }
}

pub(super) fn read(databases: &mut Databases, job: &Job) -> Result<Option<Input>, String> {
    let [aid, statistic, period] = job.args.as_slice() else {
        return Err("Expected account ID, statistic, and period".into());
    };
    let mut cohort = Job {
        kind: "persistent".into(),
        mode: job.mode.clone(),
        args: vec![
            json!(0.0),
            json!(0.0),
            aid.clone(),
            json!("hours"),
            statistic.clone(),
            period.clone(),
            Value::Null,
        ],
    };
    let identity = Input::parse(&cohort)?;

    // A cold comparison only needs the latest valid snapshot. On an old schema,
    // oversized/corrupt snapshot or missing owner, return control to the Next
    // path; it can initialize the schema, recover an older snapshot or fetch
    // upstream. Do not scan historical payloads in the shared compute worker.
    let Ok(db) = databases.progression_raw() else {
        return Ok(None);
    };
    let row = db
        .query_row(
            "SELECT CASE WHEN length(CAST(stats_json AS BLOB)) <= 12582912 THEN stats_json END,
                CASE WHEN length(CAST(achievements AS BLOB)) <= 65536 THEN achievements END
         FROM progression_snapshots INDEXED BY idx_progression_snapshots_identity_time
         WHERE mode = ?1 AND cycle_id = 'persistent' AND aid = ?2
         ORDER BY profile_updated_at DESC LIMIT 1",
            params![identity.mode.as_str(), identity.aid],
            |row| {
                Ok((
                    row.get::<_, Option<String>>(0)?,
                    row.get::<_, Option<String>>(1)?,
                ))
            },
        )
        .optional()
        .map_err(|error| error.to_string())?;
    let Some((Some(raw), Some(achievements))) = row else {
        return Ok(None);
    };
    let Some(stats) = stats_json::decode(&raw) else {
        return Ok(None);
    };
    if serde_json::from_str::<Vec<String>>(&achievements).is_err() || !valid_counters(&stats) {
        return Ok(None);
    }
    let (Some(hours), Some(raids)) = (
        stats.get("hoursPlayed").and_then(Value::as_f64),
        stats.get("pmcRaids").and_then(Value::as_f64),
    ) else {
        return Ok(None);
    };
    let pmc_kd = if stats.get("pvpStatsKnown").and_then(Value::as_bool) == Some(true) {
        stats.get("pmcKdRatio")
    } else {
        None
    };
    let killed_per_raid = if raids > 0.0
        && stats.get("pvpStatsVersion").and_then(Value::as_f64) == Some(1.0)
        && stats.get("pvpStatsKnown").and_then(Value::as_bool) != Some(false)
    {
        match stats.get("pmcKilledPmc") {
            None | Some(Value::Null) => None,
            Some(value) => {
                let Some(kills) = value.as_f64() else {
                    return Ok(None);
                };
                let result = kills / raids;
                (kills >= 0.0 && result.is_finite()).then_some(result)
            }
        }
    } else {
        None
    };
    cohort.args[0] = json!(hours);
    cohort.args[1] = json!(raids);
    cohort.args[6] = json!({
        "kd_ratio": stats.get("kdRatio"),
        "pmc_kd_ratio": pmc_kd,
        "kills_per_raid": stats.get("killsPerRaid"),
        "killed_pmc_per_raid": killed_per_raid,
        "pmc_survival_rate": stats.get("pmcSurvivalRate"),
        "longest_win_streak": stats.get("longestWinStreak"),
        "level": stats.get("level"),
    });
    Input::parse(&cohort).map(Some)
}
