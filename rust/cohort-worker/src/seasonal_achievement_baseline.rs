use rusqlite::{Connection, OptionalExtension, types::ValueRef};
use serde_json::{Value, value::RawValue};
use std::collections::HashMap;

// A valid compact JSON fragment can double in size when escaped for JSONL.
const MAX_BASELINE_BYTES: usize = 60 * 1024;

pub fn read(db: &Connection, args: &[Value]) -> Result<Value, String> {
    let [cycle, generation, generated_at] = args else {
        return Err("Expected a Seasonal publication identity".into());
    };
    let cycle = cycle
        .as_str()
        .filter(|value| !value.is_empty() && value.len() <= 64)
        .ok_or("Invalid Seasonal cycle")?;
    let generation = generation.as_i64().ok_or("Invalid population generation")?;
    let generated_at = generated_at
        .as_f64()
        .filter(|value| value.is_finite())
        .ok_or("Invalid publication time")?;

    db.prepare_cached(
        "SELECT g.payload
         FROM progression_population_current c JOIN progression_population_generations g
           ON g.mode = c.mode AND g.cycle_id = c.cycle_id AND g.generation = c.generation
         WHERE c.mode = 'seasonal' AND c.cycle_id = ?1
           AND g.generation = ?2 AND g.generated_at = ?3",
    )
    .and_then(|mut statement| {
        statement
            .query_row((cycle, generation, generated_at), |row| {
                let ValueRef::Text(payload) = row.get_ref(0)? else {
                    return Ok(Value::Null);
                };
                Ok(project(payload).map_or(Value::Null, |value| Value::String(value.into())))
            })
            .optional()
    })
    .map(|value| value.unwrap_or(Value::Null))
    .map_err(|error| error.to_string())
}

fn project(payload: &[u8]) -> Option<&str> {
    // Borrow bulky fields and keep the last value for duplicate keys, as
    // JSON.parse does. The caller still owns display value normalization.
    let fields = serde_json::from_slice::<HashMap<String, &RawValue>>(payload).ok()?;
    let metrics = fields.get("metrics")?.get();
    let metrics_present = match metrics.as_bytes().first()? {
        b'{' | b'[' | b't' => true,
        b'"' => metrics != "\"\"",
        _ => metrics.parse::<f64>().is_ok_and(|value| value != 0.0),
    };
    let baseline = fields.get("achievementBaseline")?.get();
    if !metrics_present
        || !fields.get("riskBaselines")?.get().starts_with('[')
        || !baseline.starts_with('{')
        || baseline.len() > MAX_BASELINE_BYTES
    {
        return None;
    }
    Some(baseline)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn projects_only_the_compact_baseline_and_preserves_legacy_keys() {
        let payload = br#"{"metrics":null,"metrics":{},"riskBaselines":[],"average":{"large":[1,2]},
                             "achievementBaseline":{"eligibleN":0},"achievementBaseline":{"eligibleN":1}}"#;
        assert_eq!(project(payload), Some(r#"{"eligibleN":1}"#));
        assert!(
            project(br#"{"metrics":{},"riskBaselines":{},"achievementBaseline":{}}"#).is_none()
        );
        assert!(project(br#"{"metrics":0,"riskBaselines":[],"achievementBaseline":{}}"#).is_none());
        assert!(
            project(br#"{"metrics":{},"riskBaselines":[],"achievementBaseline":{},"bad":}"#)
                .is_none()
        );
        assert!(
            project(br#"{"metrics":{},"riskBaselines":[],"achievementBaseline":null}"#).is_none()
        );
    }

    #[test]
    fn reads_only_the_current_publication_for_the_requested_identity() {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(
            "CREATE TABLE progression_population_current(mode,cycle_id,generation);
             CREATE TABLE progression_population_generations(mode,cycle_id,generation,generated_at,payload);
             INSERT INTO progression_population_current VALUES('seasonal','cycle',2);
             INSERT INTO progression_population_generations VALUES('seasonal','cycle',1,20,'{}');
             INSERT INTO progression_population_generations VALUES('seasonal','cycle',2,30,
                 '{\"metrics\":{},\"riskBaselines\":[],\"achievementBaseline\":{\"eligibleN\":4}}');
             INSERT INTO progression_population_generations VALUES('regular','cycle',2,30,
                 '{\"metrics\":{},\"riskBaselines\":[],\"achievementBaseline\":{\"eligibleN\":8}}');",
        )
        .unwrap();
        assert_eq!(
            read(&db, &[json!("cycle"), json!(2), json!(30)]).unwrap(),
            json!("{\"eligibleN\":4}")
        );
        assert_eq!(
            read(&db, &[json!("cycle"), json!(1), json!(20)]).unwrap(),
            Value::Null
        );
        assert_eq!(
            read(&db, &[json!("cycle"), json!(2), json!(20)]).unwrap(),
            Value::Null
        );
        assert_eq!(
            read(&db, &[json!("other"), json!(2), json!(30)]).unwrap(),
            Value::Null
        );
    }
}
