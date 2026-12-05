mod details;
mod encoding;
mod interval;
pub(crate) mod population;
mod series;
mod service;
mod static_risk;
mod stats_json;
mod storage;

use serde_json::{Map, Value, json};
pub use service::router;
use std::collections::HashMap;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TimelineRequest {
    pub mode: String,
    pub cycle: String,
    pub aid: u64,
    pub home: bool,
}

pub fn parse(raw: &str) -> Option<TimelineRequest> {
    let mut values: HashMap<String, Vec<String>> = HashMap::new();
    for (key, value) in url::form_urlencoded::parse(raw.as_bytes()) {
        if !matches!(key.as_ref(), "mode" | "cycle" | "aid" | "view") {
            return None;
        }
        values
            .entry(key.into_owned())
            .or_default()
            .push(value.into_owned());
    }
    let one = |key: &str| -> Option<&str> {
        let list = values.get(key)?;
        (list.len() == 1).then(|| list[0].as_str())
    };
    let mode = one("mode")?;
    if !matches!(mode, "regular" | "pve" | "seasonal") {
        return None;
    }
    let cycle = crate::config::cycle(one("cycle")?)?;
    if (mode != "seasonal") != (cycle == "persistent") {
        return None;
    }
    let aid = one("aid")?;
    if aid.is_empty() || aid.starts_with('0') || !aid.bytes().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let aid = aid
        .parse::<u64>()
        .ok()
        .filter(|aid| *aid <= 9_007_199_254_740_991)?;
    let home = match values.get("view") {
        None => false,
        Some(view) if view.len() == 1 && view[0] == "home" => true,
        _ => return None,
    };
    Some(TimelineRequest {
        mode: mode.into(),
        cycle,
        aid,
        home,
    })
}

struct Population {
    generation: f64,
    generated_at: f64,
    payload: Value,
}

impl Population {
    fn read(row: &storage::Row) -> Option<Self> {
        let generation = series::number(row, "generation")?;
        let generated_at = series::number(row, "generated_at")?;
        let payload: Value = serde_json::from_str(row.get("payload")?.as_str()?).ok()?;
        if !payload["metrics"].is_object() || !payload["riskBaselines"].is_array() {
            return None;
        }
        Some(Self {
            generation,
            generated_at,
            payload,
        })
    }
}

fn history(row: &storage::Row, counts: &storage::Row) -> Value {
    let count = |key| series::number(counts, key).unwrap_or(0.0);
    json!({
        "snapshotCount": series::number(row, "snapshots").unwrap_or(0.0),
        "allIntervalCount": count("all_intervals"),
        "changedIntervalCount": count("changed_intervals"),
        "raidIntervalCount": count("raid_intervals"),
        "tempoPointCount": count("tempo_points"),
        "formPointCount": count("form_points"),
        "intervalCount": count("changed_intervals"),
        "ready": count("raid_intervals") >= 2.0,
        "firstObservedAt": series::number(row, "first_observed_at"),
        "lastObservedAt": series::number(row, "last_observed_at"),
    })
}

fn add_comparison(metrics: &mut Map<String, Value>, payload: Option<&Value>, hours: Option<f64>) {
    let empty = Value::Null;
    let shared = payload.map(|p| &p["metrics"]).unwrap_or(&empty);
    for (key, series) in metrics {
        let shared = &shared[key.as_str()];
        let nearby = hours
            .and_then(|hours| {
                shared["byHours"].as_array()?.iter().find(|entry| {
                    entry["min"].as_f64().is_some_and(|min| hours >= min)
                        && entry["max"].as_f64().is_none_or(|max| hours < max)
                })
            })
            .unwrap_or(&empty);
        series["overall"] = shared.get("overall").cloned().unwrap_or_else(|| json!([]));
        series["nearby"] = nearby.get("points").cloned().unwrap_or_else(|| json!([]));
        series["n"] = nearby["n"].as_f64().unwrap_or(0.0).into();
        series["confidence"] = nearby["confidence"].as_f64().unwrap_or(0.0).into();
        let freshness = series["freshnessAt"]
            .as_f64()
            .unwrap_or(0.0)
            .max(shared["freshnessAt"].as_f64().unwrap_or(0.0));
        series["freshnessAt"] = if freshness == 0.0 {
            Value::Null
        } else {
            freshness.into()
        };
    }
}

pub fn full(
    request: &TimelineRequest,
    source: &storage::Source,
    cycle_starts_at: Option<i64>,
) -> Option<Value> {
    let population = source.population.as_ref().and_then(Population::read);
    let payload = population.as_ref().map(|p| &p.payload);
    let mut metrics = series::personal(&source.snapshots, &source.intervals);
    add_comparison(
        &mut metrics,
        payload,
        series::number(&source.profile, "lifetime_pvp_hours"),
    );
    let (static_score, static_reasons) = static_risk::score(&source.profile, payload);
    let (risk, long_term) =
        details::details(&source.intervals, payload, static_score, static_reasons)?;
    let points: usize = metrics
        .values()
        .filter_map(|m| m["player"].as_array())
        .map(Vec::len)
        .sum();
    let latest = metrics.get("xp").or_else(|| {
        series::METRICS
            .iter()
            .rev()
            .find_map(|key| metrics.get(*key))
    });
    let confidence = latest.and_then(|m| m["confidence"].as_f64()).unwrap_or(0.0);
    let freshness = metrics
        .values()
        .filter_map(|m| m["freshnessAt"].as_f64())
        .reduce(f64::max);
    let comparison = if let Some(population) = population {
        json!({"status": "ready", "generation": population.generation, "generatedAt": population.generated_at})
    } else {
        json!({"status": "warming", "generation": null, "generatedAt": null})
    };
    Some(json!({
        "identity": { "mode": request.mode, "cycleId": request.cycle, "aid": request.aid },
        "axis": "pmc_raids",
        "cycleStartsAt": cycle_starts_at,
        "metrics": metrics,
        "history": history(&source.history, &source.counts),
        "risk": risk,
        "longTerm": long_term,
        "n": points,
        "confidence": confidence,
        "freshnessAt": freshness,
        "comparison": comparison,
    }))
}

pub fn home(timeline: &Value) -> Value {
    let mut metrics = Map::new();
    for key in ["xp", "pvp_kd", "survival"] {
        let Some(player) = timeline["metrics"][key]["player"].as_array() else {
            continue;
        };
        let series = player.last().and_then(|point| point["seriesId"].as_f64());
        let points: Vec<_> = player
            .iter()
            .filter(|p| p["seriesId"].as_f64() == series)
            .map(|p| {
                ["pmcRaids", "value", "level", "seriesId", "observedAt"]
                    .into_iter()
                    .filter_map(|key| p.get(key).map(|value| (key.to_string(), value.clone())))
                    .collect::<Map<String, Value>>()
            })
            .collect();
        metrics.insert(key.into(), json!({"player": points}));
    }
    json!({"identity": timeline["identity"], "metrics": metrics})
}

#[cfg(test)]
mod tests {
    use super::*;
    fn row(value: Value) -> storage::Row {
        value.as_object().unwrap().clone()
    }

    #[test]
    fn assembles_population_comparison_and_compact_latest_series() {
        let request = parse("mode=regular&cycle=persistent&aid=42").unwrap();
        let mut source = storage::Source {
            profile: row(json!({
                "pmc_raids": 20, "pmc_survived": 10, "pmc_deaths": 10, "pmc_kills": 50,
                "killed_pmc": 20, "pmc_killed_pmc": 20, "prestige": 0, "longest_win_streak": 5,
                "lifetime_pvp_hours": 100,
            })),
            snapshots: vec![
                row(
                    json!({"aid":42,"point_id":1,"local_date":"2026-10-01","observed_at":1,
                    "experience":100,"pmc_raids":10,"pmc_survived":5,"pmc_deaths":5,
                    "pmc_kills":20,"killed_pmc":9,"series_id":1,"level":3,"stats_json":"{}"}),
                ),
                row(
                    json!({"aid":42,"point_id":2,"local_date":"2026-10-02","observed_at":2,
                    "experience":150,"pmc_raids":20,"pmc_survived":10,"pmc_deaths":10,
                    "pmc_kills":50,"killed_pmc":20,"series_id":2,"stats_json":"{}"}),
                ),
            ],
            intervals: vec![row(json!({
                "aid":42,"point_id":1,"local_date":"2026-10-02","observed_at":2,"elapsed_days":1,"status":"valid",
                "pmc_raids":20,"series_id":2,"delta_experience":50,"delta_pmc_raids":10,
                "delta_scav_raids":0,"delta_pmc_survived":5,"delta_pmc_deaths":5,
                "delta_pmc_kills":30,"delta_killed_pmc":11,"delta_pmc_killed_pmc":6,
            }))],
            history: row(json!({"snapshots":2,"first_observed_at":1,"last_observed_at":2})),
            counts: row(json!({"all_intervals":1,"changed_intervals":1,"raid_intervals":1})),
            population: None,
        };
        let warming = full(&request, &source, None).unwrap();
        assert_eq!(warming["comparison"]["status"], "warming");
        assert_eq!(warming["risk"]["progression"], Value::Null);
        assert_eq!(warming["longTerm"]["pmcKillsPerDay"].as_f64(), Some(11.0));

        source.intervals.push(row(json!({
            "aid":42,"point_id":2,"local_date":"2026-10-03","observed_at":3,"elapsed_days":1,"status":"valid",
            "pmc_raids":20,"series_id":2,"delta_experience":10,"delta_pmc_raids":0,
            "delta_scav_raids":1,"delta_pmc_survived":0,"delta_pmc_deaths":0,
            "delta_pmc_kills":0,"delta_killed_pmc":0,"delta_pmc_killed_pmc":0,
        })));
        let with_scav_interval = full(&request, &source, None).unwrap();
        assert_eq!(
            with_scav_interval["metrics"]["xp_per_day"],
            warming["metrics"]["xp_per_day"]
        );
        assert_eq!(with_scav_interval["longTerm"]["intervals"], 2);
        source.intervals.pop();

        let payload = json!({
            "metrics": { "xp": {
                "overall":[{"value":80}],"freshnessAt":3,
                "byHours":[{"min":100,"max":200,"points":[{"value":75}],"n":100,"confidence":0.8}]
            } },
            "riskBaselines":[],
            "progressionPercentiles":{"2026-10-02":{"killedPmcPerRaid":[0.1,0.2]}}
        });
        source.population = Some(row(
            json!({"generation":1,"generated_at":3,"payload":payload.to_string()}),
        ));
        let ready = full(&request, &source, None).unwrap();
        assert_eq!(ready["comparison"]["status"], "ready");
        assert_eq!(ready["freshnessAt"].as_f64(), Some(3.0));
        assert_eq!(ready["metrics"]["xp"]["nearby"], json!([{"value":75}]));
        assert_eq!(ready["metrics"]["xp"]["overall"], json!([{"value":80}]));
        assert_eq!(ready["risk"]["progression"].as_f64(), Some(25.0));
        assert_eq!(
            ready["risk"]["markers"][0]["reasons"],
            json!(["pmc_kills_per_raid"])
        );
        let compact = home(&ready);
        assert_eq!(compact["identity"], ready["identity"]);
        assert_eq!(
            compact["metrics"]["xp"]["player"].as_array().unwrap().len(),
            1
        );
        assert_eq!(
            compact["metrics"]["xp"]["player"][0]["value"].as_f64(),
            Some(150.0)
        );
        assert!(compact["metrics"]["xp"]["player"][0].get("level").is_none());
        assert!(compact.get("risk").is_none());
    }

    #[test]
    fn validates_exact_public_identity_and_view() {
        assert_eq!(
            parse("mode=pve&cycle=%20persistent%20&aid=42&view=home"),
            Some(TimelineRequest {
                mode: "pve".into(),
                cycle: "persistent".into(),
                aid: 42,
                home: true
            })
        );
        for query in [
            "",
            "mode=regular&cycle=persistent&aid=0",
            "mode=regular&cycle=persistent&aid=01",
            "mode=regular&cycle=persistent&aid=9007199254740992",
            "mode=regular&cycle=persistent&aid=1&aid=2",
            "mode=regular&cycle=persistent&aid=1&view=home&view=home",
            "mode=regular&cycle=persistent&aid=1&view=",
            "mode=regular&cycle=persistent&aid=1&extra=1",
            "mode=seasonal&cycle=persistent&aid=1",
            "mode=regular&cycle=s1&aid=1",
        ] {
            assert_eq!(parse(query), None, "{query}");
        }
    }
}
