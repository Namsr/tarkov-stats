//! Pure personal metric construction from captured SQLite rows.
use super::{interval, stats_json, storage::Row};
use serde_json::{Map, Value, json};
use std::collections::HashMap;

// Stored timeline metrics retain the empty-object fallback for corrupt data.
fn snapshot_stats(value: Option<&Value>) -> Map<String, Value> {
    value
        .and_then(Value::as_str)
        .and_then(stats_json::decode)
        .unwrap_or_default()
}

pub const METRICS: &[&str] = &[
    "xp",
    "survival",
    "pvp_kd",
    "ai_kd",
    "xp_per_day",
    "pmc_raids_per_day",
    "pmc_kills_per_day",
    "non_pmc_kills_per_day",
    "pmc_kills_per_raid",
    "non_pmc_kills_per_raid",
];
pub fn finite(v: Option<&Value>) -> Option<f64> {
    match v? {
        Value::Null => None,
        Value::Number(n) => n.as_f64().filter(|n| n.is_finite()),
        Value::String(s) if !s.is_empty() => {
            let s = s.trim();
            if s.is_empty() {
                Some(0.0)
            } else {
                s.parse::<f64>().ok().filter(|n| n.is_finite())
            }
        }
        Value::Bool(b) => Some(if *b { 1.0 } else { 0.0 }),
        _ => None,
    }
}
pub fn number(r: &Row, key: &str) -> Option<f64> {
    finite(r.get(key))
}
pub fn coerced(value: Option<&Value>) -> Option<f64> {
    match value? {
        Value::Null => Some(0.0),
        Value::String(s) if s.is_empty() => Some(0.0),
        _ => finite(value),
    }
}
fn ratio(kills: f64, deaths: f64) -> f64 {
    if deaths > 0.0 { kills / deaths } else { kills }
}
pub(super) fn cumulative(r: &Row, metric: &str, pvp_kills: Option<f64>) -> Option<f64> {
    if metric == "xp" {
        return number(r, "experience");
    }
    let raids = number(r, "pmc_raids")?;
    let deaths = number(r, "pmc_deaths")?;
    let kills = number(r, "pmc_kills")?;
    if raids < 0.0 || deaths < 0.0 || kills < 0.0 {
        return None;
    }
    if metric == "survival" {
        return Some((number(r, "pmc_survived")? / raids * 100.0).clamp(0.0, 100.0));
    }
    let pvp = pvp_kills?;
    if pvp < 0.0 {
        return None;
    }
    Some(if metric == "pvp_kd" {
        ratio(pvp, deaths)
    } else {
        ratio((kills - pvp).max(0.0), deaths)
    })
}
pub(super) fn snapshot_pvp_kills(r: &Row) -> Option<f64> {
    let deaths = number(r, "pmc_deaths")?;
    let stats = snapshot_stats(r.get("stats_json"));
    let exact = finite(stats.get("pmcKilledPmc"));
    let known = stats.get("pvpStatsKnown") != Some(&Value::Bool(false));
    let stored = if known {
        finite(stats.get("pmcKdRatio"))
    } else {
        None
    };
    exact.or_else(|| stored.map(|x| x * deaths)).or_else(|| {
        if !stats.contains_key("pvpStatsKnown") {
            number(r, "killed_pmc")
        } else {
            None
        }
    })
}

pub(super) fn rate(metrics: &interval::Metrics, metric: &str) -> Option<f64> {
    match metric {
        "xp_per_day" => Some(metrics.xp_day),
        "pmc_raids_per_day" => Some(metrics.raids_day),
        "pmc_kills_per_day" => Some(metrics.pvp_day),
        "non_pmc_kills_per_day" => Some(metrics.other_day),
        "pmc_kills_per_raid" => metrics.pvp_raid,
        "non_pmc_kills_per_raid" => metrics.other_raid,
        _ => None,
    }
}

fn coordinate(value: f64) -> u64 {
    if value == 0.0 { 0 } else { value.to_bits() }
}

#[derive(Clone)]
struct Point<'a> {
    row: &'a Row,
    value: f64,
    raids: f64,
    series: f64,
    observed: f64,
    id: f64,
}
fn point(p: &Point<'_>, metric: &str, rate: bool) -> Value {
    let mut out = Map::new();
    out.insert(
        "pointId".into(),
        json!(format!(
            "{metric}:player:{}",
            ryu_js::Buffer::new().format_finite(p.id)
        )),
    );
    out.insert(
        "date".into(),
        json!(
            p.row
                .get("local_date")
                .and_then(Value::as_str)
                .unwrap_or("")
        ),
    );
    out.insert("observedAt".into(), json!(p.observed));
    out.insert("pmcRaids".into(), json!(p.raids));
    if let Some(level) = number(p.row, "level") {
        out.insert("level".into(), json!(level.floor().max(0.0)));
    }
    if rate {
        for (from, to) in [
            ("period_start_at", "periodStartAt"),
            ("elapsed_days", "elapsedDays"),
            ("delta_experience", "deltaExperience"),
            ("delta_pmc_raids", "deltaPmcRaids"),
        ] {
            out.insert(
                to.into(),
                number(p.row, from).map(Value::from).unwrap_or(Value::Null),
            );
        }
    }
    out.insert("value".into(), json!(p.value));
    out.insert("seriesId".into(), json!(p.series));
    out.insert("p25".into(), Value::Null);
    out.insert("p75".into(), Value::Null);
    out.insert("n".into(), json!(1));
    out.insert("sampleN".into(), Value::Null);
    out.insert("preliminary".into(), json!(false));
    let confidence = if rate {
        1.0 / number(p.row, "elapsed_days").unwrap_or(0.0).max(1.0)
    } else {
        1.0
    };
    out.insert("confidence".into(), json!(confidence));
    Value::Object(out)
}
pub fn home_metrics(mode: &str) -> [&'static str; 3] {
    [
        "xp",
        if mode == "pve" { "ai_kd" } else { "pvp_kd" },
        "survival",
    ]
}

pub fn home(snapshots: &[Row], mode: &str) -> Map<String, Value> {
    select(snapshots, &[], &home_metrics(mode), true)
}

/// Each metric exists only when it has at least one valid personal source row.
pub fn personal(snapshots: &[Row], intervals: &[Row]) -> Map<String, Value> {
    select(snapshots, intervals, METRICS, false)
}

fn select(
    snapshots: &[Row],
    intervals: &[Row],
    metrics: &[&str],
    compact: bool,
) -> Map<String, Value> {
    let mut result = Map::new();
    let rates: Vec<_> = intervals.iter().map(interval::chart).collect();
    let pvp_kills: Vec<_> = snapshots.iter().map(snapshot_pvp_kills).collect();
    for metric in metrics {
        let rate = !matches!(*metric, "xp" | "survival" | "pvp_kd" | "ai_kd");
        let mut rows: Vec<Point<'_>> = Vec::new();
        let mut indices = HashMap::new();
        let mut freshness: Option<f64> = None;
        for (index, row) in (if rate { intervals } else { snapshots })
            .iter()
            .enumerate()
        {
            let (Some(raids), Some(series), Some(observed), Some(id), Some(_aid)) = (
                number(row, "pmc_raids"),
                number(row, "series_id"),
                number(row, "observed_at"),
                number(row, "point_id"),
                number(row, "aid"),
            ) else {
                continue;
            };
            if raids <= 0.0 {
                continue;
            }
            let value = if rate {
                rates[index]
                    .as_ref()
                    .and_then(|metrics| self::rate(metrics, metric))
            } else {
                cumulative(row, metric, pvp_kills[index])
            };
            let Some(value) = value.filter(|x| x.is_finite()) else {
                continue;
            };
            freshness = Some(freshness.map_or(observed, |old| old.max(observed)));
            let next = Point {
                row,
                value,
                raids,
                series,
                observed,
                id,
            };
            let key = (coordinate(series), coordinate(raids));
            if let Some(&index) = indices.get(&key) {
                let old: &Point<'_> = &rows[index];
                if observed > old.observed || (observed == old.observed && id > old.id) {
                    rows[index] = next;
                }
            } else {
                indices.insert(key, rows.len());
                rows.push(next);
            }
        }
        if rows.is_empty() {
            continue;
        }
        rows.sort_by(|a, b| {
            a.series
                .total_cmp(&b.series)
                .then(a.observed.total_cmp(&b.observed))
        });
        if compact {
            let series = rows.last().expect("nonempty personal series").series;
            let points = rows.iter().filter(|p| p.series == series).map(|p| {
                let mut out = json!({"pmcRaids": p.raids, "value": p.value, "seriesId": p.series, "observedAt": p.observed});
                if let Some(level) = number(p.row, "level") {
                    out["level"] = json!(level.floor().max(0.0));
                }
                out
            }).collect::<Vec<_>>();
            result.insert((*metric).into(), json!({"player": points}));
            continue;
        }
        result.insert(
            (*metric).into(),
            json!({"player":rows.iter().map(|p| point(p,metric,rate)).collect::<Vec<_>>(),
            "nearby":[],"overall":[],"n":0,"confidence":0,"freshnessAt":freshness}),
        );
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    fn row(value: Value) -> Row {
        value.as_object().unwrap().clone()
    }
    #[test]
    fn personal_points_deduplicate_and_preserve_exact_kills_and_intervals() {
        let snapshot = |id, observed, xp, series, stats| {
            row(json!({
                "aid":1,"point_id":id,"local_date":"2026-08-01","observed_at":observed,
                "experience":xp,"pmc_raids":10,"pmc_survived":5,"pmc_deaths":5,
                "pmc_kills":20,"killed_pmc":9,"series_id":series,"level":12,"stats_json":stats
            }))
        };
        let snapshots = vec![
            snapshot(1, 1, 100, 1, "{}"),
            snapshot(2, 2, 200, 1, "{\"pmcKilledPmc\":4}"),
            snapshot(3, 3, 50, 2, "{}"),
        ];
        let interval = row(
            json!({"aid":1,"point_id":8,"local_date":"2026-08-02","observed_at":2,
            "pmc_raids":10,"series_id":1,"period_start_at":1,"elapsed_days":2,"status":"valid",
            "delta_experience":100,"delta_pmc_raids":10,"delta_scav_raids":0,"delta_pmc_survived":5,
            "delta_pmc_deaths":5,"delta_pmc_kills":20,"delta_killed_pmc":9,"delta_pmc_killed_pmc":4}),
        );
        let result = personal(&snapshots, &[interval]);
        assert_eq!(result.len(), 10);
        assert_eq!(result["xp"]["player"][0]["pointId"], "xp:player:2");
        assert_eq!(result["xp"]["player"][0]["value"].as_f64(), Some(200.0));
        assert_eq!(result["xp"]["player"][1]["seriesId"].as_f64(), Some(2.0));
        assert_eq!(result["pvp_kd"]["player"][0]["value"], 0.8);
        assert_eq!(result["pmc_kills_per_day"]["player"][0]["value"], 2.0);
        assert_eq!(result["xp_per_day"]["player"][0]["confidence"], 0.5);
        assert_eq!(
            result["xp_per_day"]["player"][0]["periodStartAt"].as_f64(),
            Some(1.0)
        );
    }
    #[test]
    fn unknown_pvp_and_negative_interval_are_not_fabricated() {
        let snapshot = row(
            json!({"aid":1,"point_id":1,"local_date":"x","observed_at":1,"experience":5,
            "pmc_raids":2,"pmc_survived":1,"pmc_deaths":1,"pmc_kills":1,"killed_pmc":1,"series_id":1,
            "stats_json":"{\"pvpStatsKnown\":false}"}),
        );
        let interval = row(
            json!({"aid":1,"point_id":2,"local_date":"x","observed_at":2,"pmc_raids":2,
            "series_id":1,"elapsed_days":1,"status":"valid","delta_experience":-1}),
        );
        let result = personal(&[snapshot], &[interval]);
        assert!(result.contains_key("xp"));
        assert!(result.contains_key("survival"));
        assert!(!result.contains_key("pvp_kd"));
        assert!(!result.contains_key("xp_per_day"));
    }
}
