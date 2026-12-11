use rusqlite::{Connection, params_from_iter, types::Value as Sql};
use serde_json::{Value, json};
use std::collections::HashSet;

pub(super) fn read(db: &Connection, mode: &str, args: &[Value]) -> Result<Value, String> {
    let (query, values) = match (mode, args) {
        ("seasonal", [cycle, query]) => {
            let cycle = cycle
                .as_str()
                .filter(|s| {
                    !s.is_empty()
                        && s.len() <= 64
                        && s.bytes().enumerate().all(|(i, b)| {
                            b.is_ascii_alphanumeric() || (i > 0 && matches!(b, b'.' | b'_' | b'-'))
                        })
                })
                .ok_or("Invalid Seasonal cycle")?;
            (query, vec![Sql::from(cycle.to_string())])
        }
        ("regular" | "pve" | "arena", [query]) => (query, vec![]),
        _ => return Err("Invalid nickname search identity".into()),
    };
    let (index, profiles, index_mode, profile_mode) = match mode {
        "regular" => ("player_index", "players", "", ""),
        "pve" => (
            "pve_player_index",
            "mode_players",
            "i.mode = 'pve' AND ",
            " AND p.mode = 'pve'",
        ),
        "arena" => (
            "arena_player_index",
            "mode_players",
            "i.mode = 'arena' AND ",
            " AND p.mode = 'arena'",
        ),
        "seasonal" => (
            "seasonal_player_index",
            "player_profiles",
            "i.cycle_id = ? AND ",
            " AND p.mode='seasonal' AND p.cycle_id=i.cycle_id",
        ),
        _ => return Err("Invalid nickname index mode".into()),
    };
    let sql = |predicate: &str| {
        format!(
            "SELECT i.aid,i.nickname,p.profile_updated_at FROM {index} i
         LEFT JOIN {profiles} p ON p.aid=i.aid{profile_mode}
         WHERE {index_mode}NOT EXISTS(SELECT 1 FROM excluded_players e WHERE e.aid=i.aid)
         AND {predicate}"
        )
    };
    let tx = db.unchecked_transaction().map_err(|e| e.to_string())?;
    // Forward empty, legacy or rotating indexes to the existing TS reader,
    // which decides whether an empty sync or a previous table is authoritative.
    if !tx
        .prepare_cached(&format!(
            "SELECT 1 FROM {index} i WHERE {index_mode}1=1 LIMIT 1"
        ))
        .and_then(|mut s| s.exists(params_from_iter(&values)))
        .map_err(|e| e.to_string())?
    {
        return Ok(Value::Null);
    }

    let mut seen = HashSet::new();
    let mut results = Vec::new();
    let mut collect = |statement: &str, query_args: &[Sql]| -> Result<(), String> {
        let mut stmt = tx.prepare_cached(statement).map_err(|e| e.to_string())?;
        let mut rows = stmt
            .query(params_from_iter(values.iter().chain(query_args)))
            .map_err(|e| e.to_string())?;
        while results.len() < 12 {
            let Some(row) = rows.next().map_err(|e| e.to_string())? else {
                break;
            };
            let aid: i64 = row.get(0).map_err(|e| e.to_string())?;
            let name: String = row.get(1).map_err(|e| e.to_string())?;
            let updated: Option<f64> = row.get(2).map_err(|e| e.to_string())?;
            if !seen.insert(aid) {
                continue;
            }
            results.push(json!({"aid":aid,"name":name,"updatedAt":updated}));
        }
        Ok(())
    };
    if let Some(name) = query.as_str() {
        if name.is_empty()
            || name.len() > 15
            || !name
                .bytes()
                .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, b'_' | b'-'))
        {
            return Err("Invalid nickname".into());
        }
        let name = name.to_ascii_lowercase();
        collect(
            &sql("i.nickname_lower = ? ORDER BY i.aid LIMIT 12"),
            &[name.clone().into()],
        )?;
        collect(
            &sql(
                "i.nickname_lower >= ? AND i.nickname_lower < ? ORDER BY i.nickname_lower,i.aid LIMIT 24",
            ),
            &[name.clone().into(), format!("{name}\u{ffff}").into()],
        )?;
    } else if let Some(ids) = query
        .as_array()
        .filter(|ids| !ids.is_empty() && ids.len() <= 12)
    {
        let ids = ids
            .iter()
            .map(|id| {
                id.as_i64()
                    .filter(|id| (1..=9_007_199_254_740_991).contains(id))
                    .map(Sql::from)
                    .ok_or("Invalid account ID")
            })
            .collect::<Result<Vec<_>, _>>()?;
        let placeholders = vec!["?"; ids.len()].join(",");
        collect(&sql(&format!("i.aid IN ({placeholders})")), &ids)?;
    } else {
        return Err("Invalid nickname index query".into());
    }
    tx.commit().map_err(|e| e.to_string())?;
    Ok(json!(results))
}

// At most four local index reads in one IPC frame; misses and legacy schema
// remain per-mode fallbacks in Next.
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
