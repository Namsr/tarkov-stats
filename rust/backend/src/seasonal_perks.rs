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
async fn document(source: &crate::tracked_pve_http::Source, suffix: &str) -> Option<Value> {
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
            let name = entry["name"].as_str()?;
            let descr = entry["description"].as_str()?;
            if !(entry["points"].is_null() || entry["points"].is_i64()) {
                return None;
            }
            out.insert(
                id.to_owned(),
                json!({"group":group,"points":entry["points"],
                "ru":{"name":ru.get(name)?.as_str()?,"description":ru.get(descr)?.as_str()?},
                "en":{"name":en.get(name)?.as_str()?,"description":en.get(descr)?.as_str()?}}),
            );
        }
    }
    (!out.is_empty()).then_some(Value::Object(out))
}
// Once per collector run, never from a profile page. ID capture does not depend on catalog availability.
pub(crate) async fn collect_catalog(
    path: &Path,
    cycle: &crate::seasonal_operator::Cycle,
    source: &crate::tracked_pve_http::Source,
) -> Option<()> {
    let db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_WRITE).ok()?;
    db.busy_timeout(std::time::Duration::from_millis(250))
        .ok()?;
    db.execute_batch(SCHEMA).ok()?;
    if db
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
    if !crate::seasonal_wire::valid_perk_id(id)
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
    db.execute("INSERT OR IGNORE INTO seasonal_modifier_catalogs(cycle_id,source_id,starts_at,ends_at,definitions) VALUES(?,?,?,?,?)",params![cycle.id(),id,start,end,doc.to_string()]).ok()?;
    Some(())
}

#[cfg(test)]
mod tests {
    use super::*;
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
