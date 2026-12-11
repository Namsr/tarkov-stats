use rusqlite::{Connection, params_from_iter, types::Value as Sql};
use serde_json::{Value, json};
use std::collections::HashSet;

pub(super) fn read(db: &Connection, mode: &str, args: &[Value]) -> Result<Value, String> {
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
        _ => return Err("Invalid nickname index mode".into()),
    };
    let [query] = args else {
        return Err("Expected one nickname index query".into());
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
        .and_then(|mut s| s.exists([]))
        .map_err(|e| e.to_string())?
    {
        return Ok(Value::Null);
    }

    let mut seen = HashSet::new();
    let mut results = Vec::new();
    let mut collect = |statement: &str, values: &[Sql]| -> Result<(), String> {
        let mut stmt = tx.prepare_cached(statement).map_err(|e| e.to_string())?;
        let mut rows = stmt
            .query(params_from_iter(values))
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
