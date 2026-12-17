//! PvE and Seasonal share a legacy statistical model but differ in input
//! guards, peer references and achievement clock. Never treat this as proof.
use serde_json::{Value, json};
use std::{collections::HashSet, io::Read};

const MIN: f64 = 30.0;
const AWARD_WEIGHT: f64 = 0.18;
const SIGNALS: [(&str, &str, f64, f64, f64); 5] = [
    ("pmc_survival_rate", "pmcSurvivalRate", 0.12, 55.0, 88.0),
    ("pmc_kd_ratio", "pmcKdRatio", 0.3, 4.0, 8.0),
    ("pmc_kills_per_raid", "pmcKillsPerRaid", 0.08, 3.0, 8.0),
    ("longest_win_streak", "longestWinStreak", 0.1, 15.0, 60.0),
    ("prestige", "prestige", 0.22, 0.0, 1.0),
];
fn number(v: &Value) -> Option<f64> {
    v.as_f64().filter(|n| n.is_finite())
}
fn unknown(v: &Value) -> f64 {
    number(v).unwrap_or(f64::NAN)
}
fn clamp(n: f64) -> f64 {
    n.clamp(0.0, 1.0)
}
fn zero() -> Value {
    json!({"score":0,"tier":"low","factors":[],"sampleN":0,"basedOnSample":false})
}
fn has_signals(stats: &Value) -> bool {
    stats["pvpStatsKnown"] != false
        && number(&stats["hoursPlayed"]).is_some_and(|v| v > 0.0)
        && number(&stats["pmcRaids"]).is_some_and(|v| v > 0.0)
        && SIGNALS
            .iter()
            .all(|(_, key, _, _, _)| number(&stats[key]).is_some())
}
fn full_seasonal(stats: &Value) -> bool {
    SIGNALS
        .iter()
        .all(|(_, key, _, _, _)| number(&stats[key]).is_some_and(|v| v >= 0.0))
}
fn usable(baseline: &Value) -> bool {
    number(&baseline["n"]).is_some_and(|n| n > 0.0)
        && baseline["metrics"].as_object().is_some_and(|rows| {
            rows.values().any(|entry| {
                number(&entry["n"]).is_some_and(|n| n > 0.0)
                    && number(&entry["mean"]).is_some()
                    && number(&entry["std"]).is_some()
            })
        })
}
fn prestige(value: f64, hours: f64) -> f64 {
    if hours <= 0.0 || value < 2.0 {
        0.0
    } else {
        clamp((650.0 - hours / value) / 350.0) * clamp((value - 1.0) / 3.0)
    }
}
fn achievement(player_hours: f64, ach: &Value) -> (f64, bool) {
    if ach.is_null() {
        return (0.0, true);
    }
    let seasonal = ach["seasonal"] == true;
    let owned = ach["ownedIds"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .filter(|id| !crate::regular_risk::EVENTS.contains(id))
        .collect::<HashSet<_>>();
    let mut best = 0.0_f64;
    let mut reliable = false;
    for row in ach["stats"].as_array().into_iter().flatten() {
        let Some(id) = row["id"].as_str().filter(|id| owned.contains(id)) else {
            continue;
        };
        let owners = unknown(&row["owners"]);
        let sample = unknown(&row["samplePct"]);
        if seasonal {
            let eligible = crate::achievements::number(&row["eligibleN"]).unwrap_or(0.0);
            let Some(p20) = crate::achievements::number(&row["unlockDayP20"]).filter(|n| *n > 0.0)
            else {
                continue;
            };
            let Some(day) = number(&ach["playerUnlockDays"][id]).filter(|day| *day < p20) else {
                continue;
            };
            if eligible < MIN || owners < 10.0 || sample >= 30.0 {
                continue;
            }
            reliable = true;
            let evidence = clamp((p20 - day) / p20.max(1.0)) * clamp((30.0 - sample) / 30.0);
            best = best.max(evidence);
            continue;
        }
        let mean = number(&row["meanHours"]).unwrap_or(0.0);
        if owners < 10.0 || sample >= 30.0 || mean < 200.0 || player_hours >= mean {
            continue;
        }
        let early = number(&row["earlyHours"]).unwrap_or(mean).min(mean);
        let evidence = clamp((mean - player_hours) / (mean - early).max(mean * 0.25))
            * clamp((30.0 - sample) / 27.0);
        best = best.max(evidence);
    }
    (best, !seasonal || owned.is_empty() || reliable)
}
pub(crate) fn evaluate(mode: &str, stats: &Value, baseline: &Value, ach: &Value) -> Value {
    if !has_signals(stats)
        || match mode {
            "seasonal" => !full_seasonal(stats),
            "pve" => !usable(baseline),
            _ => true,
        }
    {
        return zero();
    }
    let hours = unknown(&stats["hoursPlayed"]);
    let sample = number(&baseline["n"]).unwrap_or(0.0);
    let based = sample >= MIN;
    let mut factors = Vec::<Value>::new();
    let mut strengths = Vec::<f64>::new();
    let mut total = 0.0_f64;
    for (name, key, weight, normal, extreme) in SIGNALS {
        let value = unknown(&stats[key]);
        let abs = if key == "prestige" {
            prestige(value, hours)
        } else {
            clamp((value - normal) / (extreme - normal))
        };
        let metric = &baseline["metrics"][name];
        let std = unknown(&metric["std"]);
        let z = (based && std > 0.0 && unknown(&metric["n"]) >= MIN)
            .then(|| (value - unknown(&metric["mean"])) / std);
        let rel = z.map_or(0.0, |z| clamp((z - 2.0) / 4.0));
        let sub = if based {
            if rel.is_nan() { rel } else { abs.max(rel) }
        } else {
            abs
        };
        let points = weight * sub * 100.0;
        total += points;
        strengths.push(clamp(points / (weight * 100.0)));
        factors.push(json!({"key":name,"value":value,"points":points,"z":z}));
    }
    let (a, available) = achievement(hours, ach);
    let points = AWARD_WEIGHT * a * 100.0;
    total += points;
    strengths.push(clamp(points / (AWARD_WEIGHT * 100.0)));
    factors
        .push(json!({"key":"ach_early","value":a,"points":points,"z":null,"available":available}));
    strengths.sort_by(|a, b| b.partial_cmp(a).unwrap_or(std::cmp::Ordering::Equal));
    let third = strengths[2];
    let bonus = (15.0 * clamp((third - 0.60) / (1.0 - 0.60))).min((100.0 - total).max(0.0));
    factors.push(json!({"key":"compound_anomaly","value":third,"points":bonus,"z":null}));
    let score = (total + bonus).round();
    let score = if score.is_nan() {
        score
    } else {
        score.min(100.0)
    };
    let tier = if score < 20.0 {
        "low"
    } else if score < 45.0 {
        "medium"
    } else if score < 70.0 {
        "high"
    } else {
        "severe"
    };
    factors.sort_by(|a, b| {
        unknown(&b["points"])
            .partial_cmp(&unknown(&a["points"]))
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    json!({"score":score,"tier":tier,"factors":factors,"sampleN":sample,"basedOnSample":based})
}
pub(crate) fn run() -> i32 {
    const LIMIT: u64 = 3 * 1024 * 1024;
    let mut bytes = Vec::new();
    let input = std::io::stdin()
        .lock()
        .take(LIMIT + 1)
        .read_to_end(&mut bytes)
        .ok()
        .filter(|len| *len as u64 <= LIMIT)
        .and_then(|_| serde_json::from_slice::<Value>(&bytes).ok());
    let Some(input) = input.filter(|value| {
        value["stats"].is_object() && matches!(value["mode"].as_str(), Some("seasonal" | "pve"))
    }) else {
        eprintln!("invalid PvE/Seasonal risk model input");
        return 2;
    };
    crate::log_json(&evaluate(
        input["mode"].as_str().unwrap(),
        &input["stats"],
        &input["baseline"],
        &input["achievements"],
    ));
    0
}
