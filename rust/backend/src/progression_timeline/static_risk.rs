use super::{series::coerced, storage::Row};
use serde_json::Value;
use std::collections::HashMap;

const SIGNALS: [(&str, f64, f64, f64); 5] = [
    ("pmc_survival_rate", 0.12, 55.0, 88.0),
    ("pmc_kd_ratio", 0.30, 4.0, 8.0),
    ("pmc_kills_per_raid", 0.08, 3.0, 8.0),
    ("longest_win_streak", 0.10, 15.0, 60.0),
    ("prestige", 0.22, 0.0, 1.0),
];
const ACHIEVEMENT_WEIGHT: f64 = 0.18;
pub(super) const BANDS: [f64; 8] = [0.0, 50.0, 100.0, 200.0, 500.0, 1000.0, 2000.0, 5000.0];

// Keep the seasonal event exclusions aligned with lib/cheater-score.ts.
const EVENTS: &[&str] = &[
    "660fe21454670811e304c045",
    "668bf47c781d446fdc083711",
    "6634cae870af846d2868dada",
    "6634ca69ee506a5c3e61be56",
    "6634c8886e083a141f4aa3f4",
    "66742c003a67b164a300fcbf",
    "66e2a7e5919bad697104f4b3",
    "670feb95a4e71050310cc14b",
    "670febed5ee0fc738a0965a4",
    "675998a894008342eb04e47f",
    "67a0e57117e34930e50075f3",
    "67a0e57b972c11a3f50773b2",
    "685d3d6b81d993fda109cdb8",
    "685d6539127e4806240f3bcd",
    "68936a7a672ffe94a509446b",
    "693a83434cb1cf587c0a63f9",
    "6984ab58ee0ae2c0d5075f33",
    "69de1be5d378f8aef8008409",
    "69de1c2be33584b09a098e93",
    "6a04f93d7a6a2b325906bb5c",
];

// Only positive finite numbers are accepted by the legacy timestamp contract.
fn legacy_timestamp_number(value: &Value) -> Option<f64> {
    fn parse(value: &Value, inside_array: bool) -> Option<f64> {
        match value {
            Value::Number(number) => number.as_f64(),
            Value::Bool(true) if !inside_array => Some(1.0),
            Value::Array(values) if values.len() == 1 => parse(&values[0], true),
            Value::String(raw) => {
                let raw = crate::config::trim(raw);
                let radix = match raw.as_bytes().get(..2) {
                    Some(b"0x" | b"0X") => 16,
                    Some(b"0o" | b"0O") => 8,
                    Some(b"0b" | b"0B") => 2,
                    _ => return raw.parse().ok(),
                };
                let digits = raw.get(2..)?;
                if digits.is_empty() {
                    return None;
                }
                digits.chars().try_fold(0_f64, |acc, digit| {
                    Some(acc * f64::from(radix) + f64::from(digit.to_digit(radix)?))
                })
            }
            _ => None,
        }
    }
    parse(value, false).filter(|number| number.is_finite())
}

pub(super) fn unlocks(rows: &[Value]) -> Option<HashMap<&str, Option<f64>>> {
    let mut result = HashMap::new();
    for row in rows {
        let (id, time) = if let Some(id) = row.as_str() {
            (id, None)
        } else {
            let id = row.get("id")?.as_str()?;
            let time = match row.get("unlockedAt") {
                None | Some(Value::Null) => None,
                Some(timestamp) => Some(
                    legacy_timestamp_number(timestamp)
                        .filter(|n| *n > 0.0)?
                        .trunc(),
                ),
            };
            (id, time)
        };
        let id = crate::config::trim(id);
        if id.is_empty() {
            return None;
        }
        let old = result.entry(id).or_insert(None);
        if old.is_none() {
            *old = time;
        }
    }
    Some(result)
}

fn achievement(profile: &Row, population: Option<&Value>) -> f64 {
    let Some(baseline) = population.map(|p| &p["achievementBaseline"]) else {
        return 0.0;
    };
    let Some(starts_at) = baseline["seasonStartsAt"].as_f64() else {
        return 0.0;
    };
    let Some(rows) = baseline["achievements"].as_array() else {
        return 0.0;
    };
    let Some(raw) = profile.get("achievements").and_then(Value::as_str) else {
        return 0.0;
    };
    let Ok(owned) = serde_json::from_str::<Vec<Value>>(raw) else {
        return 0.0;
    };
    let Some(owned) = unlocks(&owned) else {
        return 0.0;
    };
    rows.iter()
        .filter_map(|row| {
            let id = row["id"].as_str()?;
            let played_day = ((*owned.get(id)?)? - starts_at) / 86_400_000.0;
            let day_20 = coerced(row.get("unlockDayP20"))?;
            let sample_percent = row["samplePct"].as_f64()?;
            if EVENTS.contains(&id)
                || row["owners"].as_f64()? < 10.0
                || row["eligibleN"].as_f64().unwrap_or(0.0) < 30.0
                || row["timestampOwners"].as_f64().unwrap_or(0.0) < 1.0
                || day_20 <= 0.0
                || played_day >= day_20
                || sample_percent >= 30.0
            {
                return None;
            }
            let early = ((day_20 - played_day) / day_20.max(1.0)).clamp(0.0, 1.0);
            Some(early * ((30.0 - sample_percent) / 30.0).clamp(0.0, 1.0))
        })
        .fold(0.0, f64::max)
}

pub fn score(profile: &Row, population: Option<&Value>) -> (f64, Vec<&'static str>) {
    let read = |key| coerced(profile.get(key)).unwrap_or(f64::NAN);
    let raids = read("pmc_raids");
    let hours = read("lifetime_pvp_hours");
    let deaths = read("pmc_deaths");
    let exact = super::series::number(profile, "pmc_killed_pmc");
    let stored_kd = super::series::number(profile, "pmc_kd_ratio");
    let pvp_known = read("pvp_stats_known") != 0.0 || exact.is_some() || stored_kd.is_some();
    if !pvp_known || !raids.is_finite() || raids <= 0.0 || !hours.is_finite() || hours <= 0.0 {
        return (0.0, Vec::new());
    }
    let pvp = exact
        .or_else(|| stored_kd.map(|kd| kd * deaths))
        .unwrap_or_else(|| read("killed_pmc"));
    let prestige = read("prestige");
    let values = [
        read("pmc_survived") / raids * 100.0,
        if deaths == 0.0 { pvp } else { pvp / deaths },
        read("pmc_kills") / raids,
        read("longest_win_streak"),
        prestige,
    ];
    if !values.iter().all(|v| v.is_finite()) {
        return (0.0, Vec::new());
    }

    let band = BANDS.partition_point(|min| *min <= hours) - 1;
    let baseline = population
        .and_then(|p| p["riskBaselines"].as_array())
        .and_then(|rows| {
            rows.iter().find(|entry| {
                entry["min"].as_f64() == Some(BANDS[band])
                    && entry["max"].as_f64() == BANDS.get(band + 1).copied()
            })
        })
        .map(|row| &row["baseline"])
        .filter(|b| b["n"].as_f64().is_some_and(|n| n >= 30.0));

    let mut factors = Vec::new();
    let mut strengths = Vec::new();
    for ((key, weight, normal, extreme), value) in SIGNALS.into_iter().zip(values) {
        let absolute = if key == "prestige" {
            if prestige < 2.0 {
                0.0
            } else {
                ((650.0 - hours / prestige) / 350.0).clamp(0.0, 1.0)
                    * ((prestige - 1.0) / 3.0).clamp(0.0, 1.0)
            }
        } else {
            ((value - normal) / (extreme - normal)).clamp(0.0, 1.0)
        };
        let relative = baseline
            .and_then(|b| {
                let row = &b["metrics"][key];
                let std = row["std"].as_f64()?;
                (std > 0.0 && row["n"].as_f64()? >= 30.0).then(|| {
                    let mean = row["mean"].as_f64().unwrap_or(f64::NAN);
                    (((value - mean) / std - 2.0) / 4.0).clamp(0.0, 1.0)
                })
            })
            .unwrap_or(0.0);
        let points = weight * absolute.max(relative) * 100.0;
        factors.push((key, points));
        strengths.push((points / (weight * 100.0)).clamp(0.0, 1.0));
    }
    let achievement_points = ACHIEVEMENT_WEIGHT * achievement(profile, population) * 100.0;
    factors.push(("ach_early", achievement_points));
    strengths.push((achievement_points / (ACHIEVEMENT_WEIGHT * 100.0)).clamp(0.0, 1.0));
    strengths.sort_unstable_by(|a, b| b.total_cmp(a));
    let base: f64 = factors.iter().map(|(_, points)| points).sum();
    let bonus =
        (15.0 * ((strengths[2] - 0.6) / (1.0 - 0.6)).clamp(0.0, 1.0)).min((100.0 - base).max(0.0));
    factors.push(("compound_anomaly", bonus));
    factors.sort_by(|a, b| b.1.total_cmp(&a.1));
    (
        (base + bonus).round().min(100.0),
        factors
            .into_iter()
            .filter_map(|(key, points)| (points >= 1.0).then_some(key))
            .collect(),
    )
}
