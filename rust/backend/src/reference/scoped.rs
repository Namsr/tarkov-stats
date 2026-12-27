//! Only the collector fetches a live Seasonal catalog. The unversioned file
//! predates UNTAR and is frozen: never refresh it from the moving pvp-season URL.
use super::{Mode, Reference};
use crate::{
    night_ranges::catalog_document, now_ms, seasonal_operator::Cycle, seasonal_probe,
    tracked_pve_http::Source,
};
use rusqlite::{Connection, OpenFlags, OptionalExtension, TransactionBehavior, params};
use serde_json::{Value, json};
use std::{
    path::Path,
    sync::Arc,
    time::{Duration, Instant},
};

pub(crate) const ACTIVE: &str = "untar-control-s2";
pub(crate) const ARCHIVE: &str = "kord-breach-s1";
const SOURCE: &str = seasonal_probe::UNTAR_CATALOG;
const TTL_MS: i64 = 6 * 60 * 60 * 1000;
const SCHEMA: &str = "CREATE TABLE IF NOT EXISTS seasonal_achievement_catalogs(cycle_id TEXT PRIMARY KEY, source_id TEXT NOT NULL, generated_at INTEGER NOT NULL, entries_json TEXT NOT NULL)";
type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

pub(super) struct Cached {
    cycle: String,
    checked: Instant,
    entries: Arc<Value>,
    at: i64,
    unavailable: bool,
}
pub(super) type Memo = [Option<Cached>; 2];
pub(crate) enum Read {
    Current,
    Published(Value, i64),
}
pub(crate) fn legacy(root: &Value, cycle: &str) -> Option<Value> {
    let owner = match root.get("cycleId") {
        Some(id) => id.as_str()?,
        None => ARCHIVE,
    };
    if cycle == ACTIVE || owner != cycle {
        return None;
    }
    super::parse_persisted(root, Mode::Seasonal).map(|p| p.0)
}

impl Reference {
    pub(crate) async fn seasonal(&self, cycle: &str) -> (Arc<Value>, bool) {
        let mut memo = self.scoped.lock().await;
        let slot = &mut memo[usize::from(cycle == ACTIVE)];
        let old = slot.as_ref().filter(|c| c.cycle == cycle);
        let fresh = |at: i64| cycle != ACTIVE || (0..TTL_MS).contains(&(now_ms() - at));
        if let Some(c) = old
            && (c.checked.elapsed() < Duration::from_secs(2) || (cycle != ACTIVE && !c.unavailable))
        {
            return (c.entries.clone(), c.unavailable || !fresh(c.at));
        }
        let known = old.filter(|c| c.at > 0).map(|c| c.at);
        let loaded = self.storage.seasonal_reference(cycle, known).await;
        let unavailable = loaded.is_none();
        let (entries, at) = match loaded {
            Some(Read::Published(v, t)) => (Arc::new(v), t),
            _ => old.map_or_else(|| (Arc::new(json!([])), 0), |c| (c.entries.clone(), c.at)),
        };
        let stale = unavailable || !fresh(at);
        *slot = Some(Cached {
            cycle: cycle.to_owned(),
            checked: Instant::now(),
            entries: entries.clone(),
            at,
            unavailable,
        });
        (entries, stale)
    }
}

fn decode(raw: String, at: i64) -> Option<Value> {
    if at <= 0 || raw.len() > super::FILE_LIMIT {
        return None;
    }
    let v: Value = serde_json::from_str(&raw).ok()?;
    let entries = v.as_array()?;
    if entries.is_empty()
        || !super::valid_metadata(
            &v,
            &json!({"kind":"achievement_metadata","mode":"seasonal"}),
        )
    {
        return None;
    }
    let mut ids = std::collections::HashSet::with_capacity(entries.len());
    if !entries.iter().all(|p| {
        p[0].as_str()
            .is_some_and(|s| !s.is_empty() && ids.insert(s))
    }) {
        return None;
    }
    Some(v)
}
pub(crate) fn read(db: &Connection) -> Option<(Value, i64)> {
    let (at,raw):(i64,String)=db.query_row("SELECT generated_at,entries_json FROM seasonal_achievement_catalogs WHERE cycle_id=? AND source_id=? AND length(CAST(entries_json AS BLOB)) BETWEEN 1 AND ?",params![ACTIVE,SOURCE,super::FILE_LIMIT as i64],|r|Ok((r.get(0)?,r.get(1)?))).ok()?;
    Some((decode(raw, at)?, at))
}
// The common hot read checks one indexed pointer, not a 100+ KiB JSON blob.
pub(crate) fn changed(db: &Connection, known: Option<i64>) -> Option<Read> {
    if let Some(at) = known {
        let same:bool=db.query_row("SELECT EXISTS(SELECT 1 FROM seasonal_achievement_catalogs WHERE cycle_id=? AND source_id=? AND generated_at=?)",params![ACTIVE,SOURCE,at],|r|r.get(0)).ok()?;
        if same {
            return Some(Read::Current);
        }
    }
    read(db).map(|(v, t)| Read::Published(v, t))
}
fn receipt(v: &Value, at: i64) -> Value {
    json!({"cycleId":ACTIVE,"sourceId":SOURCE,"generatedAt":at,"entryCount":v.as_array().unwrap().len()})
}
fn fresh(db: &Connection, now: i64) -> Option<Value> {
    let (v, at) = read(db)?;
    (0..TTL_MS)
        .contains(&now.checked_sub(at)?)
        .then(|| receipt(&v, at))
}
fn check_scope(db: &Connection, now: i64) -> Result<()> {
    let enabled: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM season_cycles s JOIN seasonal_modifier_catalogs m ON m.cycle_id=s.cycle_id
         WHERE s.mode='seasonal' AND s.cycle_id=?1 AND s.starts_at=?2 AND s.enabled=1 AND s.upstream_contract='direct_profile'
         AND s.ends_at=m.ends_at AND m.source_id=?4 AND m.starts_at BETWEEN 1 AND ?2 AND m.ends_at>?3
         AND NOT EXISTS(SELECT 1 FROM season_cycles newer WHERE newer.mode='seasonal' AND newer.enabled=1 AND newer.cycle_id<>s.cycle_id
         AND newer.starts_at BETWEEN s.starts_at AND ?3 AND (newer.ends_at IS NULL OR newer.ends_at>?3)))",
        params![ACTIVE,seasonal_probe::UNTAR_START,now,SOURCE],|r|r.get(0))?;
    if now < seasonal_probe::UNTAR_START || !enabled {
        return Err("UNTAR publication not enabled".into());
    }
    Ok(())
}
async fn identity(source: &Source) -> Result<()> {
    let meta = catalog_document(source, "season", 512 * 1024).await?;
    let d = &meta["data"];
    if !d["id"]
        .as_str()
        .zip(d["start"].as_i64())
        .zip(d["end"].as_i64())
        .is_some_and(|((id, start), end)| seasonal_probe::untar_catalog(id, start, end, now_ms()))
    {
        return Err("UNTAR catalog identity mismatch".into());
    }
    Ok(())
}
// A publisher can release new IDs ahead of complete translations, or serve
// a partial locale while other documents roll. Never reinstate a removed ID,
// but retain known text for matching IDs when that locale has no replacement.
fn retain_translations(entries: &mut Value, prior: &Value, tasks: &Value, en: &Value, ru: &Value) {
    let by_id: std::collections::HashMap<&str, &Value> = prior
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|row| Some((row[0].as_str()?, &row[1])))
        .collect();
    for pair in entries.as_array_mut().into_iter().flatten() {
        let Some(id) = pair[0].as_str() else { continue };
        let Some(old) = by_id.get(id) else { continue };
        let task = &tasks["data"]["achievements"][id];
        for (locale, key, field) in [
            (en, "name", "nameEn"),
            (ru, "name", "nameRu"),
            (en, "description", "descriptionEn"),
            (ru, "description", "descriptionRu"),
        ] {
            let exists = task[key]
                .as_str()
                .and_then(|k| locale["data"][k].as_str())
                .is_some_and(|s| !s.trim().is_empty());
            if !exists && let Some(s) = old[field].as_str().filter(|s| !s.is_empty()) {
                pair[1][field] = json!(s);
                if field == "nameEn" {
                    pair[1]["name"] = json!(s);
                }
            }
        }
    }
}
async fn refresh(path: &Path, cycle: &str) -> Result<Value> {
    if cycle != ACTIVE
        || !Cycle::settings(now_ms())
            .is_some_and(|c| c.id() == ACTIVE && c.starts_at() == seasonal_probe::UNTAR_START)
    {
        return Err("invalid active cycle configuration".into());
    }
    let mut db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
    db.busy_timeout(Duration::from_secs(2))?;
    check_scope(&db, now_ms())?;
    if let Some(r) = fresh(&db, now_ms()) {
        return Ok(r);
    }
    let source = Source::connect().ok_or("reference transport unavailable")?;
    identity(&source).await?;
    let (tasks, en, ru) = tokio::try_join!(
        catalog_document(&source, "tasks", super::TASK_LIMIT),
        catalog_document(&source, "tasks_en", super::TRANSLATION_LIMIT),
        catalog_document(&source, "tasks_ru", super::TRANSLATION_LIMIT)
    )?;
    let mut entries =
        super::parse(Mode::Seasonal, &tasks, &en, &ru).ok_or("invalid achievement catalog")?;
    // A nonempty unrelated translation dictionary is not a valid locale.
    for lang in [&en, &ru] {
        let names = tasks["data"]["achievements"]
            .as_object()
            .ok_or("missing achievements")?;
        if !names
            .values()
            .filter_map(|row| row["name"].as_str())
            .any(|key| {
                lang["data"][key]
                    .as_str()
                    .is_some_and(|text| !text.trim().is_empty())
            })
        {
            return Err("unrelated translation document".into());
        }
    }
    if let Some((prior, _)) = read(&db) {
        retain_translations(&mut entries, &prior, &tasks, &en, &ru);
    }
    let raw = serde_json::to_string(&entries)?;
    if raw.len() > super::FILE_LIMIT {
        return Err("oversized achievement reference".into());
    }
    // Avoid publishing a mixed generation if the active upstream season
    // rolled while its three documents were in flight.
    identity(&source).await?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let now = now_ms();
    check_scope(&tx, now)?;
    tx.execute_batch(SCHEMA)?;
    if let Some(r) = fresh(&tx, now) {
        return Ok(r);
    }
    let prior_source: Option<String> = tx
        .query_row(
            "SELECT source_id FROM seasonal_achievement_catalogs WHERE cycle_id=?",
            [ACTIVE],
            |r| r.get(0),
        )
        .optional()?;
    if prior_source.as_deref().is_some_and(|s| s != SOURCE) {
        return Err("conflicting saved catalog identity".into());
    }
    tx.execute("INSERT INTO seasonal_achievement_catalogs(cycle_id,source_id,generated_at,entries_json) VALUES(?,?,?,?) ON CONFLICT(cycle_id) DO UPDATE SET generated_at=excluded.generated_at,entries_json=excluded.entries_json WHERE source_id=excluded.source_id",params![ACTIVE,SOURCE,now,raw])?;
    let r = fresh(&tx, now)
        .filter(|r| r["generatedAt"] == now && r["entryCount"] == entries.as_array().unwrap().len())
        .ok_or("catalog publication readback failed")?;
    tx.commit()?;
    Ok(r)
}
pub(crate) fn run() -> i32 {
    let args: Vec<_> = std::env::args_os().skip(2).collect();
    let [path, cycle] = args.as_slice() else {
        eprintln!("usage: refresh-seasonal-achievements PROGRESS CYCLE");
        return 2;
    };
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("catalog runtime");
    match rt.block_on(async {
        tokio::time::timeout(
            Duration::from_secs(170),
            refresh(Path::new(path), cycle.to_str().unwrap_or("")),
        )
        .await
    }) {
        Ok(Ok(value)) => {
            crate::log_json(&value);
            0
        }
        Ok(Err(e)) => {
            eprintln!("achievement catalog unavailable: {e}");
            1
        }
        Err(_) => {
            eprintln!("achievement catalog deadline");
            1
        }
    }
}
