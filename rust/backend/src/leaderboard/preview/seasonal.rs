use super::super::{Scope, exclusions, open};
use super::App;
use rusqlite::params;
use serde_json::{Value, json};
use std::{env, path::PathBuf};

pub(super) fn profile(scope: &Scope, cycle: &str, aid: i64) -> Result<Option<Value>, ()> {
    let Ok(db) = open(scope) else {
        return Ok(None);
    };
    let excluded: bool = db
        .query_row(
            &format!(
                "SELECT EXISTS(SELECT 1 FROM ({}) x WHERE x.aid=?4)",
                exclusions(scope)
            ),
            params![scope.scope, 0, scope.cycle, aid],
            |r| r.get(0),
        )
        .map_err(|_| ())?;
    if excluded {
        return Ok(None);
    }
    let path = ["PROGRESSION_SQLITE_PATH", "PROGRESSION_DB_PATH"]
        .into_iter()
        .find_map(|k| env::var_os(k).filter(|s| !s.is_empty()))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/data/progression.db"));
    let profile = crate::seasonal_reader::job(&path, cycle, aid).map_err(|_| ())?;
    Ok((!profile.is_null()).then_some(profile))
}

pub(super) async fn metrics(app: &App, cycle: &str, aid: i64) -> Result<Value, ()> {
    let now = crate::now_ms();
    let key = format!("{cycle}:{aid}:hours:trimmed_mean:all:0:");
    let fallback = format!("seasonal-cohort:{key}");
    let job = json!({"kind":"seasonal","args":[{"aid":aid,"cycleId":cycle,"dimension":"hours","statistic":"trimmed_mean","period":"all"},now]});
    let loaded = app
        .cache
        .load(key, fallback, job, now)
        .await
        .map_err(|_| ())?;
    // The existing preview reports the saved profile even if the comparison
    // has no sample or is absent. Only the matched averages depend on it.
    if loaded.value["available"] == true && loaded.value["result"]["quality"] == "sufficient" {
        Ok(loaded.value["result"]["averages"].clone())
    } else {
        Ok(Value::Null)
    }
}

fn n(value: &Value, key: &str) -> Option<f64> {
    value[key].as_f64().filter(|n| n.is_finite() && *n >= 0.)
}
fn split(x: Option<f64>, y: Option<f64>) -> Option<f64> {
    x.zip(y).and_then(|(x, y)| (y > 0.).then(|| x / y))
}
fn kd(x: Option<f64>, y: Option<f64>) -> Option<f64> {
    x.zip(y).map(|(x, y)| if y > 0. { x / y } else { x })
}
pub(super) fn render(aid: i64, cycle: &str, row: &Value, averages: &Value) -> Value {
    let c = &row["counters"];
    let stats = &row["seasonalStats"];
    let raids = n(c, "pmcRaids");
    let exact = (row["pvpStatsVersion"].as_f64() == Some(1.))
        .then(|| n(c, "pmcKilledPmc"))
        .flatten();
    let deaths = n(c, "pmcDeaths");
    let survived = n(c, "pmcSurvived");
    let total = n(stats, "totalKills").or_else(|| n(c, "pmcKills"));
    let entries = [
        ("metric.pmc_kd_ratio", "pmc_kd_ratio", 2, kd(exact, deaths)),
        (
            "metric.kd_ratio",
            "kd_ratio",
            2,
            n(stats, "kdRatio").or_else(|| kd(n(c, "pmcKills"), deaths)),
        ),
        (
            "metric.pmc_survival_rate",
            "pmc_survival_rate",
            1,
            n(stats, "pmcSurvivalRate").or_else(|| {
                survived
                    .zip(raids.filter(|n| *n > 0.))
                    .map(|(s, r)| 100. * s / r)
            }),
        ),
        (
            "metric.kills_per_raid",
            "kills_per_raid",
            2,
            n(stats, "killsPerRaid").or_else(|| split(n(c, "pmcKills"), raids)),
        ),
        (
            "seasonal.metric.pmcKillsPerRaid",
            "killed_pmc_per_raid",
            2,
            split(exact, raids),
        ),
        (
            "metric.longest_win_streak",
            "longest_win_streak",
            0,
            n(stats, "longestWinStreak").or_else(|| n(&row["staticSignals"], "longestWinStreak")),
        ),
    ];
    let metrics=entries.map(|(label,key,digits,value)| {
        let mut metric=json!({"label":label,"value":value,"average":n(&averages[key],"value"),"digits":digits});
        if key=="pmc_survival_rate" {metric["percent"]=json!(true);}
        metric
    });
    let totals = [
        ("player.totalKills", total),
        ("player.pmcKills", exact),
        ("leaderboard.preview.survived", survived),
        ("player.deaths", deaths),
    ]
    .map(|(label, value)| json!({"label":label,"value":value}));
    let name = row["nickname"]
        .as_str()
        .map_or_else(|| format!("#{aid}"), str::to_owned);
    let prestige = n(stats, "prestige").or_else(|| n(&row["staticSignals"], "prestige"));
    json!({"mode":"pvp-season","cycleId":cycle,"arenaMode":null,"aid":aid,"nickname":name,"side":row["side"],
      "level":n(stats,"level"),"prestige":prestige,"updatedAt":n(row,"profileUpdatedAt"),
      "hours":n(row,"lifetimePvpHours"),"raids":raids,"metrics":metrics,"totals":totals})
}
