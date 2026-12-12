#[path = "../../shared/nickname_index.rs"]
mod shared;
use serde_json::Value;
pub(super) use shared::read;

// A null mode means unavailable, not a successful empty match.
pub(super) fn batch(databases: &mut crate::Databases, args: &[Value]) -> Result<Value, String> {
    let [modes, cycle, query] = args else {
        return Err("Invalid nickname batch".into());
    };
    let modes = modes
        .as_array()
        .filter(|m| !m.is_empty() && m.len() <= 4)
        .ok_or("Invalid nickname modes")?;
    let mut rows = serde_json::Map::new();
    for mode in modes {
        let mode = mode
            .as_str()
            .filter(|m| matches!(*m, "regular" | "pve" | "arena" | "seasonal"))
            .ok_or("Invalid nickname mode")?;
        if rows.contains_key(mode) {
            return Err("Duplicate nickname mode".into());
        }
        let value = if mode == "seasonal" {
            databases
                .progression_raw()
                .and_then(|db| read(db, mode, &[cycle.clone(), query.clone()]))
        } else {
            databases
                .players()
                .and_then(|db| read(db, mode, std::slice::from_ref(query)))
        };
        rows.insert(mode.into(), value.unwrap_or(Value::Null));
    }
    let results = Value::Object(rows);
    Ok(
        if serde_json::to_vec(&results).is_ok_and(|b| b.len() <= 96 * 1024) {
            results
        } else {
            Value::Null
        },
    )
}
