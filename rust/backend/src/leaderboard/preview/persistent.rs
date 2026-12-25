use super::super::{Scope, open};
use super::{App, excluded};
use crate::progression_timeline::stats_json;
use rusqlite::{Connection, OpenFlags, OptionalExtension, params};
use serde_json::{Value, json};
use std::{env, path::PathBuf, time::Duration};

const COUNTERS: [&str; 14] = [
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

pub(crate) fn latest(mode: &str, aid: i64) -> rusqlite::Result<Option<Value>> {
    let path = ["PROGRESSION_SQLITE_PATH", "PROGRESSION_DB_PATH"]
        .into_iter()
        .find_map(|k| env::var_os(k).filter(|s| !s.is_empty()))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/data/progression.db"));
    let Ok(db) = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    ) else {
        return Ok(None);
    };
    db.busy_timeout(Duration::from_millis(250))?;
    let mut statement=db.prepare(
        "SELECT CASE WHEN length(CAST(stats_json AS BLOB)) <= 12582912 THEN stats_json END,
                 CASE WHEN length(CAST(achievements AS BLOB)) <= 262144 THEN achievements END
         FROM progression_snapshots INDEXED BY idx_progression_snapshots_identity_time
         WHERE mode=?1 AND cycle_id='persistent' AND aid=?2 ORDER BY profile_updated_at DESC LIMIT 8",
    )?;
    let mut rows = statement.query(params![mode, aid])?;
    while let Some(row) = rows.next()? {
        let (Ok(raw), Ok(achievements)) = (row.get_ref(0)?.as_str(), row.get_ref(1)?.as_str())
        else {
            continue;
        };
        let Some(stats) = stats_json::decode(raw) else {
            continue;
        };
        if COUNTERS.iter().any(|key| {
            stats.get(*key).is_some_and(|v| {
                !v.is_null() && !v.as_f64().is_some_and(|n| n.is_finite() && n >= 0.)
            })
        }) || serde_json::from_str::<Vec<String>>(achievements).is_err()
        {
            continue;
        }
        return Ok(Some(Value::Object(stats)));
    }
    Ok(None)
}
pub(super) fn profile(scope: &Scope, mode: &str, aid: i64) -> Result<Option<Value>, ()> {
    let Ok(db) = open(scope) else {
        return Ok(None);
    };
    if excluded(&db, aid).map_err(|_| ())? {
        return Ok(None);
    }
    if let Some(snapshot) = latest(mode, aid).map_err(|_| ())? {
        return Ok(Some(snapshot));
    }
    // The existing Regular store has no independent stats_json fallback.
    if mode != "pve" {
        return Ok(None);
    }
    let record = db
        .query_row(
            "SELECT CASE WHEN length(CAST(stats_json AS BLOB)) <= 12582912 THEN stats_json END,
           CASE WHEN achievements IS NULL THEN '[]'
                WHEN length(CAST(achievements AS BLOB)) <= 262144 THEN achievements END
         FROM players_db.mode_players WHERE mode='pve' AND aid=?1",
            [aid],
            |r| {
                Ok((
                    r.get::<_, Option<String>>(0)?,
                    r.get::<_, Option<String>>(1)?,
                ))
            },
        )
        .optional()
        .map_err(|_| ())?;
    let Some((Some(raw), Some(achievements))) = record else {
        return Ok(None);
    };
    let Some(stats) = stats_json::decode(&raw) else {
        return Ok(None);
    };
    if !stats.get("nickname").is_some_and(Value::is_string)
        || serde_json::from_str::<Value>(&achievements).is_err()
    {
        return Ok(None);
    }
    Ok(Some(Value::Object(stats)))
}

pub(super) async fn metrics(app: &App, mode: &str, aid: i64, stats: &Value) -> Result<Value, ()> {
    let hours = n(stats, "hoursPlayed").unwrap_or(0.);
    let raids = n(stats, "pmcRaids").unwrap_or(0.);
    let revision = n(stats, "profileUpdatedAt").unwrap_or(0.);
    let parser = n(stats, "pvpStatsVersion").unwrap_or(0.);
    let key = format!("native-preview-cohort-v1:{mode}:{aid}:{revision}:{parser}:{hours}:{raids}");
    let job = json!({"kind":"persistent","mode":mode,"args":[hours,raids,aid,"hours","trimmed_mean","all"]});
    let result = app
        .cache
        .load(key.clone(), key, job, crate::now_ms())
        .await
        .map_err(|_| ())?;
    Ok(if result.value["quality"] == "sufficient" {
        result.value["averages"].clone()
    } else {
        Value::Null
    })
}
pub(super) fn n(row: &Value, key: &str) -> Option<f64> {
    row[key].as_f64().filter(|n| n.is_finite() && *n >= 0.)
}
pub(super) fn split(x: Option<f64>, y: Option<f64>) -> Option<f64> {
    x.zip(y).and_then(|(x, y)| (y > 0.).then(|| x / y))
}
pub(super) fn render(
    aid: i64,
    mode: &str,
    cycle: Option<&str>,
    stats: &Value,
    averages: &Value,
) -> Value {
    let raids = n(stats, "pmcRaids");
    let known = stats["pvpStatsKnown"] == true;
    let exact = n(stats, "pmcKilledPmc");
    let pmc_ratio = crate::persistent_profile_view::killed_pmc_per_raid(stats);
    let entries = [
        (
            "metric.pmc_kd_ratio",
            "pmc_kd_ratio",
            2,
            known.then(|| n(stats, "pmcKdRatio")).flatten(),
        ),
        ("metric.kd_ratio", "kd_ratio", 2, n(stats, "kdRatio")),
        (
            "metric.pmc_survival_rate",
            "pmc_survival_rate",
            1,
            n(stats, "pmcSurvivalRate"),
        ),
        (
            "metric.kills_per_raid",
            "kills_per_raid",
            2,
            n(stats, "killsPerRaid"),
        ),
        (
            "seasonal.metric.pmcKillsPerRaid",
            "killed_pmc_per_raid",
            2,
            pmc_ratio,
        ),
        (
            "metric.longest_win_streak",
            "longest_win_streak",
            0,
            n(stats, "longestWinStreak"),
        ),
    ];
    let metrics=entries.map(|(label,key,digits,value)| {
        let mut metric=json!({"label":label,"value":value,"average":n(&averages[key],"value"),"digits":digits});
        if key=="pmc_survival_rate" {metric["percent"]=json!(true);}
        metric
    });
    let totals = [
        ("player.totalKills", n(stats, "totalKills")),
        ("player.pmcKills", known.then_some(exact).flatten()),
        ("leaderboard.preview.survived", n(stats, "pmcSurvived")),
        ("player.deaths", n(stats, "pmcDeaths")),
    ]
    .map(|(label, value)| json!({"label":label,"value":value}));
    let name = stats["nickname"]
        .as_str()
        .map_or_else(|| format!("#{aid}"), str::to_owned);
    json!({"mode":mode,"cycleId":cycle,"arenaMode":null,"aid":aid,"nickname":name,"side":stats["side"],
      "level":n(stats,"level"),"prestige":n(stats,"prestige"),"updatedAt":n(stats,"profileUpdatedAt"),
      "hours":n(stats,"hoursPlayed"),"raids":raids,"metrics":metrics,"totals":totals})
}

#[cfg(test)]
mod exact_tests {
    use super::*;
    #[test]
    fn preview_does_not_show_explicitly_unknown_exact_kills() {
        let mut stats =
            json!({"pmcRaids":10,"pmcKilledPmc":5,"pvpStatsVersion":1,"pvpStatsKnown":false});
        let value = |stats: &Value| {
            let card = render(1, "regular", None, stats, &json!({}));
            card["metrics"]
                .as_array()
                .unwrap()
                .iter()
                .find(|r| r["label"] == "seasonal.metric.pmcKillsPerRaid")
                .unwrap()["value"]
                .clone()
        };
        assert!(value(&stats).is_null());
        stats["pvpStatsKnown"] = json!(true);
        stats["pmcKilledPmc"] = json!(0);
        assert_eq!(value(&stats), 0.0);
    }
}
