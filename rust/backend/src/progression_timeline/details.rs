use super::{
    interval::{Counters, Metrics},
    series::{coerced, number},
    storage::Row,
};
use serde_json::{Value, json};

pub(super) const ANOMALIES: [(&str, &str, f64); 6] = [
    ("killedPmcPerRaid", "pmc_kills_per_raid", 0.25),
    ("pvpKd", "pvp_kd", 0.25),
    ("survivalRate", "survival_rate", 0.15),
    ("xpPerPmcRaid", "xp_per_pmc_raid", 0.15),
    ("allPmcKillsPerRaid", "all_kills_per_pmc_raid", 0.10),
    ("pmcRaidsPerDay", "pmc_raids_per_day", 0.10),
];

struct Interval<'a> {
    date: &'a str,
    ended_at: f64,
    days: f64,
    counters: Counters,
    metrics: Metrics,
}

impl<'a> Interval<'a> {
    fn read(row: &'a Row) -> Option<Self> {
        if row.get("status").and_then(Value::as_str) != Some("valid") {
            return None;
        }
        let days = number(row, "elapsed_days")?;
        let counters = Counters::read(row, "delta_")?;
        let metrics = counters.metrics(days, true)?;
        Some(Self {
            date: row.get("local_date")?.as_str()?,
            ended_at: coerced(row.get("observed_at"))?,
            days,
            counters,
            metrics,
        })
    }
    fn values(&self) -> [Option<f64>; ANOMALIES.len()] {
        anomaly_values(&self.metrics)
    }
}

fn anomaly_values(metrics: &Metrics) -> [Option<f64>; ANOMALIES.len()] {
    [
        metrics.pvp_raid,
        Some(metrics.pvp_kd),
        metrics.survival,
        metrics.xp_raid,
        metrics.all_kills_raid,
        Some(metrics.raids_day),
    ]
}

pub(super) fn population_values(row: &Row) -> Option<[Option<f64>; ANOMALIES.len()]> {
    if row.get("status").and_then(Value::as_str) != Some("valid") {
        return None;
    }
    let metrics = Counters::read(row, "")?.metrics(number(row, "elapsed_days")?, true)?;
    Some(anomaly_values(&metrics))
}

fn percentile(value: f64, mut population: Vec<f64>) -> f64 {
    if population.len() <= 1 {
        return if population.is_empty() { 0.0 } else { 50.0 };
    }
    population.sort_unstable_by(f64::total_cmp);
    let below = population.partition_point(|sample| *sample < value);
    let equal = population.partition_point(|sample| *sample <= value) - below;
    let rank = below as f64 + equal.saturating_sub(1) as f64 / 2.0;
    (rank / (population.len() - 1) as f64 * 100.0).clamp(0.0, 100.0)
}

fn anomaly(
    entry: &Interval<'_>,
    eligible: &[Interval<'_>],
    population: &Value,
) -> (f64, Vec<(&'static str, f64)>) {
    let mut score = 0.0;
    let mut reasons = Vec::new();
    for (index, ((metric, reason, weight), value)) in
        ANOMALIES.iter().zip(entry.values()).enumerate()
    {
        let Some(value) = value.filter(|v| v.is_finite()) else {
            continue;
        };
        let values = match population[entry.date][*metric].as_array() {
            Some(values) => values
                .iter()
                .filter_map(Value::as_f64)
                .filter(|v| v.is_finite())
                .collect(),
            None => eligible
                .iter()
                .filter(|row| row.date == entry.date)
                .filter_map(|row| row.values()[index])
                .filter(|v| v.is_finite())
                .collect(),
        };
        let contribution = ((percentile(value, values) - 95.0) / 5.0).clamp(0.0, 1.0) * weight;
        score += contribution;
        if contribution > 0.0 {
            reasons.push((*reason, contribution));
        }
    }
    reasons.sort_by(|a, b| b.1.total_cmp(&a.1));
    (score, reasons)
}

fn long_term(player: &[Interval<'_>]) -> Option<Value> {
    let mut totals = Counters::default();
    let mut days = 0.0;
    for interval in player {
        totals.add_legacy(interval.counters);
        days += interval.days;
    }
    let metrics = if player.is_empty() {
        None
    } else {
        Some(totals.metrics(days, false)?)
    };
    Some(json!({
        "xpPerDay": metrics.as_ref().map(|m| m.xp_day),
        "raidsPerDay": metrics.as_ref().map(|m| m.raids_day),
        "pmcKillsPerDay": metrics.as_ref().map(|m| m.pvp_day),
        "pmcKillsPerRaid": metrics.as_ref().and_then(|m| m.pvp_raid),
        "nonPmcKillsPerDay": metrics.as_ref().map(|m| m.other_day),
        "nonPmcKillsPerRaid": metrics.as_ref().and_then(|m| m.other_raid),
        "survivalRate": metrics.as_ref().and_then(|m| m.survival).map(|v| v * 100.0),
        "pvpKd": metrics.as_ref().map(|m| m.pvp_kd),
        "aiKd": metrics.as_ref().map(|m| m.ai_kd),
        "overallPmcKd": metrics.as_ref().map(|m| m.overall_kd),
        "intervals": player.len(),
        "coveredRaids": totals.raids,
    }))
}

pub fn details(
    rows: &[Row],
    population: Option<&Value>,
    static_score: f64,
    static_reasons: Vec<&str>,
) -> Option<(Value, Value)> {
    let mut player: Vec<_> = rows.iter().filter_map(Interval::read).collect();
    // The former details query ordered equal timestamps by local date.
    player.sort_by(|a, b| a.ended_at.total_cmp(&b.ended_at).then(a.date.cmp(b.date)));
    let scored: Vec<_> = if let Some(population) = population {
        player
            .iter()
            .map(|entry| anomaly(entry, &player, &population["progressionPercentiles"]))
            .collect()
    } else {
        Vec::new()
    };
    let recent = &scored[scored.len().saturating_sub(14)..];
    let recent_intervals = &player[player.len() - recent.len()..];
    let new_raids: f64 = recent_intervals.iter().map(|row| row.counters.raids).sum();
    let longest = recent_intervals
        .iter()
        .map(|row| row.days)
        .fold(1.0, f64::max);
    let count = recent.len() as f64;
    let confidence = (count / 3.0).min(new_raids / 20.0).min(1.0) * (1.0 / longest);
    let tier = if count >= 3.0 && new_raids >= 20.0 && longest <= 1.0 {
        "high"
    } else if confidence >= 0.5 {
        "medium"
    } else {
        "low"
    };
    let mut top: Vec<_> = recent
        .iter()
        .map(|(score, _)| score.clamp(0.0, 1.0))
        .collect();
    top.sort_unstable_by(|a, b| b.total_cmp(a));
    top.truncate(3);
    let progression = top
        .first()
        .map(|max| 0.7 * max + 0.3 * (top.iter().sum::<f64>() / top.len() as f64));
    let weight = if progression.is_some() {
        (0.6 * confidence * 1e12).round() / 1e12
    } else {
        0.0
    };
    let static_contribution = static_score * (1.0 - weight);
    let progression_contribution = progression.unwrap_or(0.0) * 100.0 * weight;
    let mut all_reasons: Vec<_> = recent
        .iter()
        .flat_map(|(_, reasons)| reasons.iter())
        .collect();
    all_reasons.sort_by(|a, b| b.1.total_cmp(&a.1));
    let mut reasons = Vec::new();
    for (reason, _) in all_reasons {
        if !reasons.contains(reason) {
            reasons.push(*reason);
        }
    }
    let markers: Vec<_> = player
        .iter()
        .zip(scored)
        .filter(|(_, (score, _))| *score > 0.0)
        .map(|(row, (score, reasons))| {
            json!({
                "endedAt": row.ended_at, "date": row.date, "score": score * 100.0,
                "reasons": reasons.iter().map(|(reason, _)| reason).collect::<Vec<_>>(),
            })
        })
        .collect();
    Some((
        json!({
            "combined": (static_contribution + progression_contribution).clamp(0.0, 100.0).round(),
            "static": static_score,
            "progression": progression.map(|v| v * 100.0),
            "confidence": {"value": confidence, "tier": tier},
            "staticContribution": static_contribution,
            "progressionContribution": progression_contribution,
            "staticReasons": static_reasons,
            "reasons": reasons,
            "markers": markers,
        }),
        long_term(&player)?,
    ))
}
