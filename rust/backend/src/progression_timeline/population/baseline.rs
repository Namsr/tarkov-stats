use super::{
    super::{details, series::number, static_risk::unlocks_by},
    Scope, each,
    metric::{band, hours_band, interpolated},
    population_sql,
};
use rusqlite::{Connection, Result, params};
use serde_json::{Map, Value, json};
use std::collections::HashMap;

const LATEST_PROFILE: &str = "FROM player_profiles p JOIN progression_snapshots s ON s.id = (
    SELECT latest.id FROM progression_snapshots latest
    WHERE latest.mode = p.mode AND latest.cycle_id = p.cycle_id AND latest.aid = p.aid
    ORDER BY latest.profile_updated_at DESC, latest.id DESC LIMIT 1
  )
  WHERE p.mode = ? AND p.cycle_id = ? AND p.confirmed_banned = 0
    AND NOT EXISTS (SELECT 1 FROM excluded_players e WHERE e.aid = p.aid)";
const DAY: f64 = 86_400_000.0;

fn mean_std(values: &[f64]) -> (f64, f64) {
    if values.is_empty() {
        return (0.0, 0.0);
    }
    let mean = values.iter().copied().fold(0.0, |sum, n| sum + n) / values.len() as f64;
    let variance = values.iter().fold(0.0, |sum, value| {
        let difference = value - mean;
        sum + difference * difference
    }) / values.len() as f64;
    (
        mean,
        if variance.is_nan() {
            variance
        } else {
            variance.max(0.0).sqrt()
        },
    )
}

pub fn risk(db: &Connection, scope: Scope<'_>) -> Result<Vec<Value>> {
    let sql = format!(
        "SELECT p.lifetime_pvp_hours, s.pmc_raids, s.pmc_survived,
        s.pmc_deaths, s.pmc_kills, s.killed_pmc, s.longest_win_streak, s.prestige {LATEST_PROFILE}"
    );
    let mut result = Vec::new();
    for index in 0..super::super::static_risk::BANDS.len() {
        let mut n = 0;
        let mut values: [Vec<f64>; 5] = Default::default();
        each(
            db,
            &sql,
            params![scope.mode, scope.cycle],
            |row| -> Result<()> {
                let number = |key| number(&row, key);
                if number("lifetime_pvp_hours").and_then(hours_band) != Some(index) {
                    return Ok(());
                }
                n += 1;
                let (Some(raids), Some(survived), Some(deaths), Some(kills), Some(pvp)) = (
                    number("pmc_raids").filter(|raids| *raids > 0.0),
                    number("pmc_survived"),
                    number("pmc_deaths"),
                    number("pmc_kills"),
                    number("killed_pmc"),
                ) else {
                    return Ok(());
                };
                values[0].push(survived / raids * 100.0);
                values[1].push(if deaths > 0.0 { pvp / deaths } else { pvp });
                values[2].push(kills / raids);
                values[3].extend(number("longest_win_streak"));
                values[4].extend(number("prestige"));
                Ok(())
            },
        )?;
        let metrics: Map<String, Value> = [
            "pmc_survival_rate",
            "pmc_kd_ratio",
            "pmc_kills_per_raid",
            "longest_win_streak",
            "prestige",
        ]
        .into_iter()
        .zip(values)
        .filter(|(_, entries)| !entries.is_empty())
        .map(|(key, entries)| {
            let (mean, std) = mean_std(&entries);
            (
                key.into(),
                json!({"n": entries.len(), "mean": mean, "std": std}),
            )
        })
        .collect();
        let (min, max) = band(index);
        result.push(json!({"min": min, "max": max, "baseline": {"n": n, "metrics": metrics}}));
    }
    Ok(result)
}

#[derive(Default)]
struct Achievement {
    owners: usize,
    hours: Vec<f64>,
    days: Vec<f64>,
}

fn p20(sorted: &[f64]) -> Option<f64> {
    sorted
        .get((sorted.len().saturating_sub(1) as f64 * 0.2).floor() as usize)
        .copied()
}

// Only positive finite numbers are accepted by the legacy timestamp contract.
fn timestamp_number(value: &Value) -> Option<f64> {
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

pub fn achievements(db: &Connection, scope: Scope<'_>, starts_at: Option<f64>) -> Result<Value> {
    let sql = format!(
        "SELECT p.aid, p.lifetime_pvp_hours, s.achievements {LATEST_PROFILE}
      AND s.achievements IS NOT NULL AND json_valid(s.achievements)"
    );
    let mut eligible = 0;
    let mut indices = HashMap::new();
    let mut achievements: Vec<(String, Achievement)> = Vec::new();
    let collator = crate::search::collator().map_err(|error| {
        rusqlite::Error::InvalidParameterName(format!("default ICU collation: {error}"))
    })?;
    each(
        db,
        &sql,
        params![scope.mode, scope.cycle],
        |row| -> Result<()> {
            let Some(items) = row["achievements"]
                .as_str()
                .and_then(|raw| serde_json::from_str::<Vec<Value>>(raw).ok())
            else {
                return Ok(());
            };
            let Some(mut deduplicated) = unlocks_by(&items, timestamp_number) else {
                return Ok(());
            };
            // JS Map keeps the first insertion position even after adding a
            // timestamp. A stable sort retains it for equivalent ICU strings.
            let mut unlocks: Vec<_> = items
                .iter()
                .filter_map(|item| {
                    item.as_str()
                        .or_else(|| item.get("id").and_then(Value::as_str))
                })
                .map(crate::config::trim)
                .filter_map(|id| deduplicated.remove(id).map(|timestamp| (id, timestamp)))
                .collect();
            if unlocks.iter().all(|(id, _)| {
                id.bytes()
                    .all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit())
            }) {
                unlocks.sort_unstable_by_key(|(id, _)| *id);
            } else {
                unlocks.sort_by(|(left, _), (right, _)| collator.compare(left, right));
            }
            eligible += 1;
            let hours = number(&row, "lifetime_pvp_hours").filter(|hours| *hours >= 0.0);
            for (id, unlocked_at) in unlocks {
                let index = *indices.entry(id.to_owned()).or_insert_with(|| {
                    achievements.push((id.to_owned(), Achievement::default()));
                    achievements.len() - 1
                });
                let entry = &mut achievements[index].1;
                // One latest snapshot per unique profile and one parsed entry per ID.
                entry.owners += 1;
                entry.hours.extend(hours);
                if let Some((unlocked_at, starts_at)) = unlocked_at.zip(starts_at) {
                    let day = (unlocked_at - starts_at) / DAY;
                    if day.is_finite() && day >= 0.0 {
                        entry.days.push(day);
                    }
                }
            }
            Ok(())
        },
    )?;
    if eligible == 0 {
        return Ok(Value::Null);
    }
    let achievements: Vec<_> = achievements
        .into_iter()
        .map(|(id, mut entry)| {
            let (mean, std) = mean_std(&entry.hours);
            entry.hours.sort_unstable_by(f64::total_cmp);
            entry.days.sort_unstable_by(f64::total_cmp);
            let divisor = if entry.hours.len() >= 500 { 100 } else { 20 };
            let unlock_index = entry.hours.len().div_ceil(divisor).saturating_sub(1);
            json!({"id": id, "owners": entry.owners, "eligibleN": eligible,
            "samplePct": entry.owners as f64 / eligible as f64 * 100.0,
            "meanHours": mean, "stdHours": std, "earlyHours": p20(&entry.hours).unwrap_or(mean),
            "unlockHours": entry.hours.get(unlock_index).copied().unwrap_or(mean),
            "unlockDayP20": p20(&entry.days), "timestampOwners": entry.days.len()})
        })
        .collect();
    Ok(json!({"eligibleN": eligible, "seasonStartsAt": starts_at, "achievements": achievements}))
}

pub fn percentiles(db: &Connection, scope: Scope<'_>) -> Result<Map<String, Value>> {
    let sql = population_sql(super::super::storage::DETAIL_INTERVAL_SQL, "i");
    let mut result = Map::new();
    let mut date = None;
    let mut daily: [Vec<f64>; 6] = Default::default();
    let flush = |date: String, daily: &mut [Vec<f64>; 6], result: &mut Map<String, Value>| {
        let mut grid = Map::new();
        for ((name, _, _), values) in details::ANOMALIES.into_iter().zip(daily) {
            if !values.is_empty() {
                values.sort_unstable_by(f64::total_cmp);
                let percentiles: Vec<_> = (0..=100)
                    .map(|p| interpolated(values, p as f64 / 100.0))
                    .collect();
                grid.insert(name.into(), json!(percentiles));
                values.clear();
            }
        }
        result.insert(date, Value::Object(grid));
    };
    each(
        db,
        &sql,
        params![scope.mode, scope.cycle],
        |row| -> Result<()> {
            let Some(values) = details::population_values(&row) else {
                return Ok(());
            };
            let local_date = row["local_date"].as_str().unwrap_or_default();
            if date.as_deref() != Some(local_date)
                && let Some(previous) = date.replace(local_date.to_owned())
            {
                flush(previous, &mut daily, &mut result);
            }
            for (samples, value) in daily.iter_mut().zip(values) {
                samples.extend(value.filter(|v| v.is_finite()));
            }
            Ok(())
        },
    )?;
    if let Some(date) = date {
        flush(date, &mut daily, &mut result);
    }
    Ok(result)
}
