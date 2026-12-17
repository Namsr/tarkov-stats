//! Display-only Arena anomaly scoring. Never updates the moderation ledger.
use super::{MODES, PARSER_VERSION, condition, number, proportional};
use rusqlite::{Connection, types::Value as Sql};
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;

const METRICS: [&str; 4] = [
    "kd_ratio",
    "win_rate",
    "kills_per_match",
    "damage_per_match",
];
const MIN_PEERS: usize = 30;
const CALCULATION: i64 = 4;
const MAX_SAFE: i64 = 9_007_199_254_740_991;

struct Target {
    hours: Option<f64>,
    matches: Option<f64>,
    metrics: [Option<f64>; 4],
    version: Option<f64>,
    parser: Option<f64>,
    fetched: Option<f64>,
}
impl Target {
    fn supported(&self) -> bool {
        self.parser == Some(PARSER_VERSION as f64)
    }
    fn eligible(&self) -> bool {
        self.supported() && self.matches.is_some_and(|count| count >= 1.)
    }
}
type Window = ([Option<f64>; 4], u32);
fn window(db: &Connection, mode: &str, aid: i64, target: &Target) -> rusqlite::Result<Window> {
    let Some((hours, matches)) = target
        .hours
        .zip(target.matches)
        .filter(|_| mode != "overall")
    else {
        return Ok(([None; 4], 30));
    };
    for percent in [10, 15, 20, 30] {
        let hour = proportional(hours, percent);
        let match_count = proportional(matches, percent);
        let range = [
            Some(hour.min),
            Some(hour.max),
            Some(match_count.min),
            Some(match_count.max),
        ];
        let (where_sql, bindings) = condition(mode, Some(aid), range);
        let count: usize = db
            .prepare_cached(&format!(
                "SELECT COUNT(*) FROM (SELECT 1 FROM arena_mode_stats WHERE {where_sql} LIMIT 30)"
            ))?
            .query_row(rusqlite::params_from_iter(bindings), |row| {
                Ok(row.get::<_, i64>(0)? as usize)
            })?;
        if count >= MIN_PEERS {
            return Ok((range, percent));
        }
    }
    Ok(([None; 4], 30))
}
#[derive(Clone, Copy, Default)]
struct Metric {
    count: usize,
    mean: Option<f64>,
    std: Option<f64>,
}
struct Summary {
    count: usize,
    percent: u32,
    metrics: [Metric; 4],
}
fn query(
    db: &Connection,
    condition: &str,
    bindings: Vec<Sql>,
    percent: u32,
) -> rusqlite::Result<Summary> {
    let names = METRICS.join(",");
    let anchors = METRICS
        .map(|key| {
            format!(
                "MIN(CASE WHEN typeof({key}) IN ('integer','real') THEN {key} END) AS {key}_anchor"
            )
        })
        .join(",");
    let means=METRICS.map(|key|format!("anchors.{key}_anchor + AVG(CASE WHEN typeof(eligible.{key}) IN ('integer','real') THEN eligible.{key}-anchors.{key}_anchor END) AS {key}_mean")).join(",");
    let aggregates = METRICS
        .map(|key| {
            format!(
                "COUNT(CASE WHEN typeof(eligible.{key}) IN ('integer','real') THEN 1 END),
        means.{key}_mean,AVG(CASE WHEN typeof(eligible.{key}) IN ('integer','real')
        THEN (eligible.{key}-means.{key}_mean)*(eligible.{key}-means.{key}_mean) END)"
            )
        })
        .join(",");
    // Same centered two-pass variance as the legacy population path; keeping
    // it in SQLite avoids a large process-side vector for cold overall risk.
    db.prepare_cached(&format!(
        "WITH eligible AS (SELECT {names} FROM arena_mode_stats WHERE {condition}),
        anchors AS (SELECT {anchors} FROM eligible),
        means AS (SELECT {means} FROM eligible CROSS JOIN anchors)
        SELECT COUNT(*),{aggregates} FROM eligible CROSS JOIN means"
    ))?
    .query_row(rusqlite::params_from_iter(bindings), |row| {
        let mut metrics = [Metric::default(); 4];
        for (index, metric) in metrics.iter_mut().enumerate() {
            let column = 1 + 3 * index;
            *metric = Metric {
                count: row.get::<_, i64>(column)? as usize,
                mean: number(row, column + 1)?,
                std: number(row, column + 2)?.map(|variance| variance.max(0.).sqrt()),
            };
        }
        Ok(Summary {
            count: row.get::<_, i64>(0)? as usize,
            percent,
            metrics,
        })
    })
}
fn summary(
    db: &Connection,
    mode: &str,
    aid: i64,
    target: &Target,
) -> rusqlite::Result<Option<Summary>> {
    if !target.eligible() {
        return Ok(None);
    }
    let (ranges, percent) = window(db, mode, aid, target)?;
    let (condition, bindings) = condition(mode, Some(aid), ranges);
    query(db, &condition, bindings, percent).map(Some)
}
fn unavailable(mode: &str, reason: &str, peers: usize, percent: u32) -> Value {
    let reason_metric = if reason == "insufficient_peers" {
        "insufficient_peers"
    } else {
        "missing_metric"
    };
    let metrics = METRICS
        .into_iter()
        .map(|name| (name.into(), metric(None, 0, reason_metric)))
        .collect::<Map<_, _>>();
    let mut result =
        json!({"mode":mode,"score":null,"peerCount":peers,"reasons":[reason],"metrics":metrics});
    if mode != "overall" {
        result["percent"] = json!(percent);
    }
    result
}
fn metric(value: Option<f64>, count: usize, reason: &str) -> Value {
    json!({"value":value,"count":count,"mean":null,"std":null,"z":null,"points":null,"available":false,"reason":reason})
}
fn evaluate(mode: &str, target: Option<&Target>, summary: Option<Summary>) -> Value {
    let overall = mode == "overall";
    let target = target.filter(|t| t.supported());
    let Some(matches) = target.and_then(|t| t.matches) else {
        return unavailable(
            mode,
            if overall {
                "target_below_minimum_matches"
            } else {
                "target_unavailable"
            },
            0,
            30,
        );
    };
    if matches < 1. {
        return unavailable(mode, "target_below_minimum_matches", 0, 30);
    }
    let target = target.expect("validated");
    let summary = summary.unwrap_or(Summary {
        count: 0,
        percent: 30,
        metrics: [Metric::default(); 4],
    });
    if !overall && summary.count < MIN_PEERS {
        return unavailable(mode, "insufficient_peers", summary.count, summary.percent);
    }
    let mut points = None::<f64>;
    let mut reasons = Vec::new();
    let mut metrics = Map::new();
    for (i, key) in METRICS.into_iter().enumerate() {
        let sample = summary.metrics[i];
        let value = target.metrics[i];
        let display = match value.zip(sample.mean).zip(sample.std) {
            _ if value.is_none() => metric(None, sample.count, "missing_metric"),
            Some(((value, mean), std)) if sample.count >= MIN_PEERS => {
                if std == 0. {
                    json!({"value":value,"count":sample.count,"mean":mean,"std":std,"z":null,
                       "points":null,"available":false,"reason":"zero_std"})
                } else {
                    let z = (value - mean) / std;
                    let score = 100. * ((z - 2.) / 4.).clamp(0., 1.);
                    points = Some(points.map_or(score, |prior| prior.max(score)));
                    if score > 0. {
                        reasons.push(format!("high_{key}"));
                    }
                    json!({"value":value,"count":sample.count,"mean":mean,"std":std,"z":z,
                        "points":score,"available":true,"reason":null})
                }
            }
            _ => metric(value, sample.count, "insufficient_peers"),
        };
        metrics.insert(key.into(), display);
    }
    if points.is_none() {
        reasons.push("no_available_metrics".into());
    }
    let mut answer = json!({"mode":mode,"score":points.map(f64::round),"peerCount":summary.count,"reasons":reasons,"metrics":metrics});
    if !overall {
        answer["percent"] = json!(summary.percent);
    }
    answer
}
fn tier(score: f64) -> &'static str {
    if score < 20. {
        "low"
    } else if score < 45. {
        "medium"
    } else if score < 70. {
        "high"
    } else {
        "severe"
    }
}
fn read(db: &mut Connection, aid: i64, evaluated_at: i64) -> rusqlite::Result<Value> {
    let tx = db.transaction()?;
    let targets = {
        let mut stmt=tx.prepare_cached("SELECT arena_mode,hours,games_count,kd_ratio,win_rate,kills_per_match,damage_per_match,
          upstream_version,parser_version,fetched_at FROM arena_mode_stats s WHERE aid=?1
          AND NOT EXISTS(SELECT 1 FROM excluded_players e WHERE e.aid=s.aid)")?;
        stmt.query_map([aid], |r| {
            Ok((
                r.get::<_, String>(0)?,
                Target {
                    hours: number(r, 1)?,
                    matches: number(r, 2)?,
                    metrics: [number(r, 3)?, number(r, 4)?, number(r, 5)?, number(r, 6)?],
                    version: number(r, 7)?,
                    parser: number(r, 8)?,
                    fetched: number(r, 9)?,
                },
            ))
        })?
        .collect::<rusqlite::Result<BTreeMap<_, _>>>()?
    };
    let Some(overall) = targets.get("overall").filter(|row| row.supported()) else {
        return Ok(Value::Null);
    };
    let overall_eval = evaluate(
        "overall",
        Some(overall),
        summary(&tx, "overall", aid, overall)?,
    );
    let mut modes = Vec::with_capacity(MODES.len() - 1);
    for mode in &MODES[1..] {
        let mode = *mode;
        let target = targets.get(mode);
        let sample = target
            .map(|row| summary(&tx, mode, aid, row))
            .transpose()?
            .flatten();
        modes.push(evaluate(mode, target, sample));
    }
    let score = overall_eval["score"].as_f64();
    let data = json!({"aid":aid,"score":score,"tier":score.map(tier),"overall":overall_eval,"modes":modes,
        "freshness":{"fetchedAt":overall.fetched,"profileUpdatedAt":overall.version,"evaluatedAt":evaluated_at},
        "version":{"upstream":overall.version,"parser":overall.parser,"calculation":CALCULATION}});
    tx.commit()?;
    Ok(data)
}
pub(super) fn run(db: &mut Connection, args: &[Value]) -> Result<Value, String> {
    let [aid, at] = args else {
        return Err("Invalid Arena risk arguments".into());
    };
    let valid = |id: &Value| id.as_i64().filter(|n| (1..=MAX_SAFE).contains(n));
    let (Some(aid), Some(at)) = (valid(aid), valid(at)) else {
        return Err("Invalid Arena risk identity".into());
    };
    read(db, aid, at).map_err(|error| error.to_string())
}
