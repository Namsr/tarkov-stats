//! Immutable, version-matched historical observations; never fetch when reading.
use rusqlite::{Connection, OpenFlags, OptionalExtension, params};
use serde_json::{Value, json};
use std::path::Path;
pub(crate) const SCHEMA: &str = include_str!("seasonal_perks.sql");
fn table(db: &Connection, name: &str) -> rusqlite::Result<bool> {
    db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name=?1)",
        [name],
        |r| r.get(0),
    )
}
pub(crate) fn decorate(
    db: &Connection,
    cycle: &str,
    aid: i64,
    v: i64,
    profile: &mut Value,
) -> rusqlite::Result<()> {
    if !profile["selectedSeasonalPerkIds"].is_array() && table(db, "seasonal_profile_observations")?
    {
        let raw: Option<String> = db.query_row("SELECT personal_perk_ids FROM seasonal_profile_observations WHERE cycle_id=? AND aid=? AND profile_updated_at=?",
            params![cycle,aid,v], |r|r.get::<_,Option<String>>(0)).optional()?.flatten();
        if let Some(value) = raw.and_then(|s| serde_json::from_str::<Value>(&s).ok())
            && let Some(ids) = crate::seasonal_wire::perk_ids(&value)
        {
            profile["personalSeasonalPerkIds"] = json!(ids);
        }
    }
    let ids = profile["selectedSeasonalPerkIds"]
        .as_array()
        .or_else(|| profile["personalSeasonalPerkIds"].as_array());
    if let Some(ids) = ids
        && table(db, "seasonal_modifier_catalogs")?
    {
        let raw:Option<String>=db.query_row("SELECT definitions FROM seasonal_modifier_catalogs WHERE cycle_id=?1 AND ?2 BETWEEN starts_at AND ends_at",params![cycle,v],|r|r.get(0)).optional()?;
        if let Some(all) = raw.and_then(|s| serde_json::from_str::<Value>(&s).ok()) {
            let selected = ids
                .iter()
                .filter_map(|id| {
                    let key = id.as_str()?;
                    Some((key.to_owned(), all.get(key)?.clone()))
                })
                .collect::<serde_json::Map<_, _>>();
            profile["seasonalPerkDefinitions"] = Value::Object(selected);
        }
    }
    Ok(())
}
pub(crate) async fn document(
    source: &crate::tracked_pve_http::Source,
    suffix: &str,
) -> Option<Value> {
    let url = source.seasonal_profile_url(
        url::Url::parse(&format!(
            "https://json.tarkov.dev/pvp-season/season{suffix}"
        ))
        .ok()?,
    );
    let mut res = source.client.get(&url).send().await.ok()?;
    if !res.status().is_success() || res.url().as_str() != url {
        return None;
    }
    let mut buf = Vec::new();
    while let Some(c) = res.chunk().await.ok()? {
        if buf.len() + c.len() > 512 * 1024 {
            return None;
        }
        buf.extend_from_slice(&c);
    }
    serde_json::from_slice(&buf).ok()
}
fn definitions(meta: &Value, ru: &Value, en: &Value) -> Option<Value> {
    let mut out = serde_json::Map::new();
    for group in ["common", "personal"] {
        for entry in meta["perks"][group].as_array()? {
            let id = entry["id"].as_str()?;
            if !crate::seasonal_wire::valid_perk_id(id) || out.contains_key(id) {
                return None;
            }
            let (Some(name), Some(descr)) = (entry["name"].as_str(), entry["description"].as_str())
            else {
                continue;
            };
            let localized = |translations: &Value| {
                let text = |key: &str| {
                    translations
                        .get(key)?
                        .as_str()
                        .filter(|s| !s.trim().is_empty())
                };
                Some(json!({"name":text(name)?,"description":text(descr)?}))
            };
            let (Some(ru), Some(en)) = (localized(ru), localized(en)) else {
                continue;
            };
            if !(entry["points"].is_null() || entry["points"].is_i64()) {
                return None;
            }
            out.insert(
                id.to_owned(),
                json!({"group":group,"points":entry["points"],"ru":ru,"en":en}),
            );
        }
    }
    (!out.is_empty()).then_some(Value::Object(out))
}
// Add new fully translated IDs without rewriting historical definitions.
fn save_catalog(
    db: &mut Connection,
    cycle: &str,
    id: &str,
    start: i64,
    end: i64,
    doc: &Value,
) -> Option<()> {
    let tx = db
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .ok()?;
    let prior: Option<String> = tx.query_row(
        "SELECT definitions FROM seasonal_modifier_catalogs WHERE cycle_id=? AND source_id=? AND starts_at=? AND ends_at=?",
        params![cycle,id,start,end], |r| r.get(0)).optional().ok()?;
    if let Some(raw) = prior {
        if cycle != "untar-control-s2" {
            return Some(());
        }
        let mut saved: serde_json::Map<String, Value> = serde_json::from_str(&raw).ok()?;
        let count = saved.len();
        for (key, value) in doc.as_object()? {
            saved.entry(key.as_str()).or_insert_with(|| value.clone());
        }
        if saved.len() != count {
            tx.execute(
                "UPDATE seasonal_modifier_catalogs SET definitions=? WHERE cycle_id=?",
                params![serde_json::to_string(&saved).ok()?, cycle],
            )
            .ok()?;
        }
    } else {
        tx.execute("INSERT INTO seasonal_modifier_catalogs(cycle_id,source_id,starts_at,ends_at,definitions) VALUES(?,?,?,?,?)",params![cycle,id,start,end,doc.to_string()]).ok()?;
    }
    tx.commit().ok()
}

// Once per collector run, never from a profile page. ID capture does not depend on catalog availability.
pub(crate) async fn collect_catalog(
    path: &Path,
    cycle: &crate::seasonal_operator::Cycle,
    source: &crate::tracked_pve_http::Source,
) -> Option<()> {
    let mut db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_WRITE).ok()?;
    db.busy_timeout(std::time::Duration::from_millis(250))
        .ok()?;
    db.execute_batch(SCHEMA).ok()?;
    if cycle.id() != "untar-control-s2"
        && db
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM seasonal_modifier_catalogs WHERE cycle_id=?)",
                [cycle.id()],
                |r| r.get::<_, bool>(0),
            )
            .ok()?
    {
        return Some(());
    }
    let (meta, ru, en) = tokio::join!(
        document(source, ""),
        document(source, "_ru"),
        document(source, "_en")
    );
    let meta = meta?;
    let data = &meta["data"];
    let start = data["start"].as_i64()?;
    let end = data["end"].as_i64()?;
    let id = data["id"].as_str()?;
    let (scope_start, scope_end) = cycle.options().bounds();
    let pinned = std::env::var("SEASONAL_CATALOG_ID")
        .ok()
        .filter(|v| !v.is_empty());
    if (cycle.id() == "untar-control-s2" && id != crate::seasonal_probe::UNTAR_CATALOG)
        || !crate::seasonal_wire::valid_perk_id(id)
        || end <= start
        || end < scope_start
        || scope_end.is_some_and(|e| e < start)
        // Local collection may begin after the game season opened. Its start
        // must belong to this exact upstream season, not just overlap it.
        || !pinned.map_or((start..=end).contains(&scope_start), |x| x == id)
    {
        return None;
    }
    let doc = definitions(data, &ru?["data"], &en?["data"])?;
    save_catalog(&mut db, cycle.id(), id, start, end, &doc)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn late_translations_only_add_ids_in_the_same_catalog() {
        let mut db = Connection::open_in_memory().unwrap();
        db.execute_batch(SCHEMA).unwrap();
        let cycle = "untar-control-s2";
        let a = "a".repeat(24);
        let b = "b".repeat(24);
        let data = json!({"perks":{"common":[{"id":a,"name":"one","description":"desc"}],
            "personal":[{"id":b,"name":"two","description":"desc","points":2}]}});
        let en = json!({"one":"First","two":"Second","desc":"Text"});
        let mut ru = json!({"one":"Первый","desc":"Текст"});
        let first = definitions(&data, &ru, &en).unwrap();
        assert!(first.get(&b).is_none());
        save_catalog(&mut db, cycle, "source", 1, 100, &first).unwrap();
        ru["one"] = json!("Edited");
        ru["two"] = json!("Второй");
        let next = definitions(&data, &ru, &en).unwrap();
        assert!(save_catalog(&mut db, cycle, "wrong", 1, 100, &next).is_none());
        save_catalog(&mut db, cycle, "source", 1, 100, &next).unwrap();
        let mut p = json!({"selectedSeasonalPerkIds":[a,b]});
        decorate(&db, cycle, 1, 50, &mut p).unwrap();
        assert_eq!(p["seasonalPerkDefinitions"][&a]["ru"]["name"], "Первый");
        assert_eq!(p["seasonalPerkDefinitions"][&b]["ru"]["name"], "Второй");
    }
    #[test]
    fn archive_requires_exact_version_and_never_promotes_personal_to_full() {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch("CREATE TABLE seasonal_profile_observations(cycle_id TEXT,aid INTEGER,profile_updated_at INTEGER,personal_perk_ids TEXT,PRIMARY KEY(cycle_id,aid,profile_updated_at)); INSERT INTO seasonal_profile_observations VALUES('s',1,99,'[]');").unwrap();
        let mut p = json!({});
        decorate(&db, "s", 1, 100, &mut p).unwrap();
        assert_eq!(p, json!({}));
        decorate(&db, "other", 1, 99, &mut p).unwrap();
        assert_eq!(p, json!({}));
        decorate(&db, "s", 2, 99, &mut p).unwrap();
        assert_eq!(p, json!({}));
        decorate(&db, "s", 1, 99, &mut p).unwrap();
        assert_eq!(p, json!({"personalSeasonalPerkIds":[]}));
        let mut p = json!({"selectedSeasonalPerkIds":[]});
        decorate(&db, "s", 1, 99, &mut p).unwrap();
        assert_eq!(p, json!({"selectedSeasonalPerkIds":[]}));
    }
    #[test]
    fn selection_preserves_more_than_64_and_separates_unknown_from_empty() {
        let raw = json!((0..130).map(|id| format!("{id:024x}")).collect::<Vec<_>>());
        assert_eq!(crate::seasonal_wire::perk_ids(&raw).unwrap().len(), 130);
        assert!(crate::seasonal_wire::perk_ids(&Value::Null).is_none());
        assert!(crate::seasonal_wire::perk_ids(&json!(["bad"])).is_none());
        assert!(
            crate::seasonal_wire::perk_ids(&json!([]))
                .unwrap()
                .is_empty()
        );
    }
}
