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
    let job = json!({"kind":"seasonal","args":[{"aid":aid,"cycleId":cycle,"dimension":"hours","statistic":"trimmed_mean","period":"all"},app.config.archive_end(cycle,now).unwrap_or(now)]});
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

use super::persistent::{n, render as render_persistent, split};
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
    let normalized = json!({
        "nickname":row["nickname"],"side":row["side"],"level":n(stats,"level"),
        "prestige":n(stats,"prestige").or_else(||n(&row["staticSignals"],"prestige")),
        "profileUpdatedAt":n(row,"profileUpdatedAt"),"hoursPlayed":n(row,"lifetimePvpHours"),
        "pmcRaids":raids,"pmcKilledPmc":exact,"pmcDeaths":deaths,"pmcSurvived":survived,"totalKills":total,
        "pvpStatsVersion":row["pvpStatsVersion"],"pvpStatsKnown":exact.is_some(),"pmcKdRatio":kd(exact,deaths),
        "kdRatio":n(stats,"kdRatio").or_else(||kd(n(c,"pmcKills"),deaths)),
        "pmcSurvivalRate":n(stats,"pmcSurvivalRate").or_else(||survived.zip(raids.filter(|n|*n>0.)).map(|(s,r)|100.*s/r)),
        "killsPerRaid":n(stats,"killsPerRaid").or_else(||split(n(c,"pmcKills"),raids)),
        "longestWinStreak":n(stats,"longestWinStreak").or_else(||n(&row["staticSignals"],"longestWinStreak")),
    });
    render_persistent(aid, "pvp-season", Some(cycle), &normalized, averages)
}
