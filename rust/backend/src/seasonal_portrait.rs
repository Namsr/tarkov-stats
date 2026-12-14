use crate::{config, seasonal_reader, tarkov_profile_parser};
use serde_json::{Value, json};
use std::{env, path::Path};

fn metric(v: &Value) -> Option<f64> {
    v.as_f64().filter(|n| n.is_finite())
}
fn ts(v: &Value) -> Option<f64> {
    tarkov_profile_parser::number(v)
        .filter(|n| *n > 0.0)
        .map(|n| if n < 10_000_000_000.0 { n * 1000.0 } else { n })
}
fn by(n: &Value, d: &Value) -> Option<f64> {
    metric(n)
        .zip(metric(d))
        .filter(|(_, d)| *d > 0.0)
        .map(|(n, d)| n / d)
        .filter(|n| n.is_finite())
}
fn appearance(p: &Value) -> Vec<Value> {
    p["seasonalAchievements"].as_array().into_iter().flatten().filter_map(|row|{
        let id=row["id"].as_str().filter(|s|!s.is_empty())?;
        Some(json!({"id":id,"unlockedAt":ts(&row["unlockedAt"]),"name":null,"nameRu":null,"description":null,"descriptionRu":null,
            "imageUrl":null,"rarity":null,"owners":null,"eligibleN":null,"percentage":null,"officialPercentage":null}))
    }).collect()
}
fn present<'a>(a: &'a Value, b: &'a Value) -> &'a Value {
    if a.is_null() { b } else { a }
}
fn skills(p: &Value) -> Vec<Value> {
    p["commonSkills"].as_array().into_iter().flatten().filter_map(|row|{
        let id=row["Id"].as_str().or_else(||row["id"].as_str()).filter(|s|!s.is_empty())?;
        Some(json!({"id":id,"progress":metric(present(&row["Progress"],&row["progress"])),
            "pointsEarnedDuringSession":metric(present(&row["PointsEarnedDuringSession"],&row["pointsEarnedDuringSession"])),
            "lastAccess":ts(present(&row["LastAccess"],&row["lastAccess"]))}))
    }).collect()
}
pub(crate) fn project(p: &Value) -> Value {
    let c = &p["counters"];
    let s = &p["seasonalStats"];
    let lifetime = metric(&p["lifetimePvpHours"]);
    let pmc = metric(&c["pmcRaids"]);
    let level = metric(&s["level"]);
    let pmc_kd = metric(&s["pmcKdRatio"]);
    let pmc_survival = metric(&s["pmcSurvivalRate"])
        .or_else(|| by(&c["pmcSurvived"], &c["pmcRaids"]).map(|n| n * 100.0));
    let prestige = metric(&s["prestige"]).or_else(|| metric(&p["staticSignals"]["prestige"]));
    let kd = if s.is_object() {
        metric(&s["kdRatio"])
    } else {
        by(&c["pmcKills"], &c["pmcDeaths"])
    };
    let killed_per_raid = (p["pvpStatsVersion"] == 1
        && metric(&c["pmcKilledPmc"]).is_some_and(|n| n >= 0.0))
    .then(|| by(&c["pmcKilledPmc"], &c["pmcRaids"]))
    .flatten();
    let achievements = appearance(p);
    let labelled = achievements
        .iter()
        .cloned()
        .map(|mut current| {
            current["name"] = current["id"].clone();
            current["rarity"] = json!("common");
            current
        })
        .collect::<Vec<_>>();
    let master=p["weaponMastery"].as_array().into_iter().flatten().filter_map(|row|{
        Some(json!({"id":row["id"].as_str()?,"progress":metric(&row["progress"])?,"weapon":null,"level":null}))
    }).collect::<Vec<_>>();
    json!({
      "comparisonStats":{
        "hoursPlayed":lifetime,"killedPmcPerRaid":killed_per_raid,"pmcRaids":pmc,"kdRatio":kd,
        "pmcKdRatio":pmc_kd.or_else(||by(&c["killedPmc"],&c["pmcDeaths"])),
        "killsPerRaid":metric(&s["killsPerRaid"]).or_else(||by(&c["pmcKills"],&c["pmcRaids"])),
        "pmcSurvivalRate":pmc_survival,"longestWinStreak":metric(present(&s["longestWinStreak"],&p["staticSignals"]["longestWinStreak"])),
        "level":level
      },
      "viewModel":{
        "identity":{"aid":p["aid"],"mode":"seasonal","cycleId":p["cycleId"],"nickname":p["nickname"]},
        "mode":"seasonal","cycleId":p["cycleId"],
        "sectionOrder":["overview","progression","risk","comparison","statistics","achievements","mastering","skills"],
        "freshness":{"profileUpdatedAt":ts(&p["profileUpdatedAt"]),"lastAccessAt":ts(&p["lastAccessAt"]),"capturedAt":null},
        "overview":{"lifetimePvpHours":lifetime,"pmcKdRatio":pmc_kd,"pmcSurvivalRate":pmc_survival,"pmcRaids":pmc},
        "progression":{"level":level,"experience":metric(&c["experience"]),"prestige":prestige,
           "achievementsCount":metric(&s["achievementsCount"]).unwrap_or(achievements.len() as f64)},
        "risk":null,
        "comparison":{"lifetimePvpHours":lifetime,"pmcRaids":pmc,"cohortMode":"seasonal","cohortCycleId":p["cycleId"]},
        "statistics":{
          "totalRaids":metric(&s["totalRaids"]).or_else(||pmc.zip(metric(&c["scavRaids"])).map(|(a,b)|a+b)),
          "survivedRaids":metric(&s["survivedRaids"]),"pmcRaids":pmc,"scavRaids":metric(&c["scavRaids"]),
          "survivalRate":metric(&s["survivalRate"]),"pmcSurvivalRate":pmc_survival,"kdRatio":metric(&s["kdRatio"]),
          "pmcKdRatio":pmc_kd,"totalKills":metric(&s["totalKills"]).or_else(||metric(&c["pmcKills"])),
          "pmcKills":metric(&c["killedPmc"]),"deaths":metric(&s["deaths"]).or_else(||metric(&c["pmcDeaths"])),
          "runThrough":metric(&s["runThrough"]),"level":level,"prestige":prestige
        },
        "achievements":{"items":achievements},
        "skills":{"kind":"seasonal","items":skills(p),"achievements":achievements},
        "mastering":{"items":master},"seasonalAchievements":labelled
      }
    })
}
pub(crate) fn run() -> i32 {
    let args = env::args_os().skip(2).collect::<Vec<_>>();
    let [path, cycle, aid] = args.as_slice() else {
        eprintln!("usage: tarkov-backend render-seasonal-profile PROGRESSION CYCLE AID");
        return 2;
    };
    let cycle = cycle
        .to_str()
        .and_then(config::cycle)
        .filter(|c| c != "persistent");
    let aid = aid
        .to_str()
        .and_then(|s| s.parse::<i64>().ok())
        .filter(|aid| (1..=9_007_199_254_740_991).contains(aid));
    let Some((cycle, aid)) = cycle.zip(aid) else {
        eprintln!("invalid Seasonal stored identity");
        return 2;
    };
    match seasonal_reader::job(Path::new(path), &cycle, aid) {
        Ok(p) if p.is_null() => {
            crate::log_json(&Value::Null);
            0
        }
        Ok(p) => {
            crate::log_json(&project(&p));
            0
        }
        Err(e) => {
            eprintln!("Seasonal profile projection failed: {e}");
            1
        }
    }
}
