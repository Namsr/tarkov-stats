//! Read-only calculation for the background display publication, not risk scoring.
use super::{MAX_VECTOR_BYTES, VectorBudget};
use rusqlite::{Connection, types::ValueRef};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

const UNLOCK_P1_MIN: usize = 500;

pub(super) fn calculate(db: &Connection, mode: &str) -> Result<Value, String> {
    let (table, filter) = match mode {
        "regular" => ("players", "1=1"),
        "pve" => ("mode_players", "p.mode='pve'"),
        _ => return Err("Invalid achievement publication mode".into()),
    };
    let tx = db.unchecked_transaction().map_err(|e| e.to_string())?;
    let query = format!(
        "SELECT p.hours,p.achievements FROM {table} p WHERE {filter}
        AND NOT EXISTS(SELECT 1 FROM excluded_players e WHERE e.aid=p.aid)"
    );
    let mut sets: BTreeMap<String, Vec<f64>> = BTreeMap::new();
    let mut budget = VectorBudget {
        used: 0,
        limit: MAX_VECTOR_BYTES,
    };
    let mut total = 0;
    {
        let mut stmt = tx.prepare(&query).map_err(|e| e.to_string())?;
        let mut rows = stmt.query([]).map_err(|e| e.to_string())?;
        while let Some(row) = rows.next().map_err(|e| e.to_string())? {
            total += 1;
            let raw = row.get_ref(1).map_err(|e| e.to_string())?;
            let raw = match raw {
                ValueRef::Null => continue,
                ValueRef::Text([]) => continue,
                ValueRef::Text(bytes) if bytes.len() <= 65536 => bytes,
                _ => return Ok(Value::Null),
            };
            // Legacy object-shaped rows, invalid counters and unexpected types
            // remain with SQLite JSON1, preserving its historical semantics.
            let Ok(ids) = serde_json::from_slice::<Vec<String>>(raw) else {
                return Ok(Value::Null);
            };
            if ids.is_empty() {
                continue;
            }
            let hours = match row.get_ref(0).map_err(|e| e.to_string())? {
                ValueRef::Integer(n) if (0..=9_007_199_254_740_991).contains(&n) => n as f64,
                ValueRef::Real(n) if (0.0..1e100).contains(&n) => n,
                _ => return Ok(Value::Null),
            };
            for id in ids.iter().map(String::as_str).collect::<BTreeSet<_>>() {
                if id.is_empty() || id.len() > 256 {
                    return Ok(Value::Null);
                }
                if !sets.contains_key(id) && sets.len() >= 4096 {
                    return Ok(Value::Null);
                }
                budget.push_item(sets.entry(id.to_string()).or_default(), hours)?;
            }
        }
    }
    tx.commit().map_err(|e| e.to_string())?;
    let achievements = sets.into_iter().map(|(id, mut hours)| {
        hours.sort_unstable_by(f64::total_cmp);
        let count = hours.len();
        let mean = compensated_sum(hours.iter().copied()) / count as f64;
        let square = compensated_sum(hours.iter().map(|x| x*x)) / count as f64;
        let denom = if count>=UNLOCK_P1_MIN {100} else {20};
        json!({"ach_id":id,"owners":count,"meanHours":mean,"stdHours":(square-mean*mean).max(0.0).sqrt(),
            "earlyHours":hours[count.div_ceil(5)-1],"unlockHours":hours[count.div_ceil(denom)-1]})
    }).collect::<Vec<_>>();
    Ok(json!({"mode":mode,"total":total,"achievements":achievements}))
}

fn compensated_sum(values: impl Iterator<Item = f64>) -> f64 {
    let (mut sum, mut correction) = (0.0_f64, 0.0_f64);
    for value in values {
        let next = sum + value;
        correction += if sum.abs() >= value.abs() {
            (sum - next) + value
        } else {
            (value - next) + sum
        };
        sum = next;
    }
    sum + correction
}
