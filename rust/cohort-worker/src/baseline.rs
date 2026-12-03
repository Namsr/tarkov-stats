use rusqlite::{Connection, params_from_iter};
use serde_json::{Map, Value, json};

const METRICS: [&str; 4] = [
    "pmc_survival_rate",
    "pmc_kd_ratio",
    "pmc_kills_per_raid",
    "longest_win_streak",
];

pub struct Query {
    table: &'static str,
    min_hours: Option<f64>,
    max_hours: Option<f64>,
}

impl Query {
    pub fn parse(mode: &str, args: &[Value]) -> Result<Self, String> {
        let table = match mode {
            "regular" => "players",
            "pve" => "pve_players",
            "arena" => "arena_players",
            _ => return Err("Invalid baseline game mode".into()),
        };
        let [min_hours, max_hours] = args else {
            return Err("Expected two baseline bounds".into());
        };
        let bound = |value: &Value| {
            if value.is_null() {
                return Ok(None);
            }
            value
                .as_f64()
                .filter(|value| value.is_finite() && *value >= 0.0)
                .map(Some)
                .ok_or_else(|| "Invalid baseline playtime range".to_string())
        };
        Ok(Self {
            table,
            min_hours: bound(min_hours)?,
            max_hours: bound(max_hours)?,
        })
    }
}

pub fn compute(db: &Connection, query: &Query) -> rusqlite::Result<Value> {
    let table = query.table;
    let mut sql = "SELECT COUNT(*)".to_string();
    for metric in METRICS {
        sql.push_str(&format!(
            ", COUNT(CASE WHEN {metric} > 0 THEN 1 END),
             AVG(CASE WHEN {metric} > 0 THEN {metric} END),
             AVG(CASE WHEN {metric} > 0 THEN {metric} * {metric} END)"
        ));
    }
    sql.push_str(&format!(
        " FROM {table} WHERE NOT EXISTS (SELECT 1 FROM excluded_players tombstone WHERE tombstone.aid = {table}.aid)"
    ));
    let mut bounds = Vec::with_capacity(2);
    if let Some(min) = query.min_hours {
        sql.push_str(" AND hours >= ?");
        bounds.push(min);
    }
    if let Some(max) = query.max_hours {
        sql.push_str(" AND hours < ?");
        bounds.push(max);
    }
    db.prepare_cached(&sql)?
        .query_row(params_from_iter(bounds), |row| {
            let mut metrics = Map::new();
            for (index, metric) in METRICS.into_iter().enumerate() {
                let column = 1 + index * 3;
                let n: i64 = row.get(column)?;
                let mean = row.get::<_, Option<f64>>(column + 1)?.unwrap_or(0.0);
                let square_mean = row.get::<_, Option<f64>>(column + 2)?.unwrap_or(0.0);
                let variance = square_mean - mean * mean;
                let std = if variance <= 0.0 {
                    0.0
                } else {
                    variance.sqrt()
                };
                metrics.insert(metric.into(), json!({"n": n, "mean": mean, "std": std}));
            }
            Ok(json!({"n": row.get::<_, i64>(0)?, "metrics": metrics}))
        })
}
