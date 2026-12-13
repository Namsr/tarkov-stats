use rusqlite::{Connection, params_from_iter, types::Value as Sql};
use serde_json::{Value, json};
use std::collections::HashSet;

pub(crate) fn read(db: &Connection, mode: &str, args: &[Value]) -> Result<Value, String> {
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
    let tx = db.unchecked_transaction().map_err(|e| e.to_string())?;
    // The active directory wins as soon as it has one row, even if it has no
    // match for this query. Only an empty or rotating directory can use the
    // reserve. A synced but legitimately empty index is not an outage.
    let populated = |table: &str| {
        tx.prepare_cached(&format!(
            "SELECT i.nickname_lower FROM {table} i WHERE {index_mode}1=1 LIMIT 1"
        ))
        .and_then(|mut s| s.exists(params_from_iter(&values)))
    };
    let current = populated(index);
    let previous = format!("{index}_previous");
    let table = if matches!(current, Ok(true)) {
        index
    } else if populated(&previous).unwrap_or(false) {
        &previous
    } else {
        let scope = if mode == "seasonal" {
            "cycle_id=? AND "
        } else {
            ""
        };
        let synced = current.is_ok()
            && tx
                .prepare_cached(&format!(
                    "SELECT 1 FROM {index}_meta WHERE {scope}key='synced_at'"
                ))
                .and_then(|mut s| s.exists(params_from_iter(&values)))
                .unwrap_or(false);
        return Ok(if synced { json!([]) } else { Value::Null });
    };
    // Index-only databases predate profile timestamps. Keep those rows and
    // return null, never remove the exclusion check.
    let columns = match mode {
        "regular" => "profile_updated_at",
        "seasonal" => "profile_updated_at,mode,cycle_id",
        _ => "profile_updated_at,mode",
    };
    let has_metadata = tx
        .prepare_cached(&format!("SELECT {columns} FROM {profiles} LIMIT 1"))
        .is_ok();
    let (updated, join) = if has_metadata {
        (
            "p.profile_updated_at",
            format!("LEFT JOIN {profiles} p ON p.aid=i.aid{profile_mode}"),
        )
    } else {
        ("NULL", String::new())
    };
    let sql = |predicate: &str| {
        format!(
            "SELECT i.aid,i.nickname,{updated} FROM {table} i {join}
         WHERE {index_mode}NOT EXISTS(SELECT 1 FROM excluded_players e WHERE e.aid=i.aid)
         AND {predicate}"
        )
    };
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

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn synced_empty_and_index_only_are_not_outages() {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(
            "CREATE TABLE player_index(aid,nickname,nickname_lower);
            CREATE TABLE player_index_meta(key,value);
            CREATE TABLE excluded_players(aid);",
        )
        .unwrap();
        let search = || read(&db, "regular", &[json!("Alice")]).unwrap();
        assert_eq!(search(), Value::Null);
        db.execute_batch("INSERT INTO player_index_meta VALUES('synced_at',1)")
            .unwrap();
        assert_eq!(search(), json!([]));
        db.execute_batch(
            "INSERT INTO player_index VALUES(7,'Alice','alice');
            ALTER TABLE player_index RENAME TO player_index_previous;",
        )
        .unwrap();
        assert_eq!(search(), json!([{"aid":7,"name":"Alice","updatedAt":null}]));
        db.execute_batch("INSERT INTO excluded_players VALUES(7)")
            .unwrap();
        assert_eq!(search(), json!([]));
        db.execute_batch(
            "DELETE FROM excluded_players;
            CREATE TABLE player_index AS SELECT 8 aid,'Betty' nickname,'betty' nickname_lower;",
        )
        .unwrap();
        assert_eq!(search(), json!([]));
        db.execute_batch("DROP TABLE excluded_players").unwrap();
        assert!(read(&db, "regular", &[json!("Betty")]).is_err());
    }
}
