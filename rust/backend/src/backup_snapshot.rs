//! SQLite backup postcondition, with private bounded Arena history payload validation.
use crate::{
    arena_history_payload::{self as payload, Chunk, Schema},
    progression_timeline::stats_json,
};
use rusqlite::{Connection, OpenFlags};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, VecDeque},
    path::Path,
    time::Duration,
};

const MAX_CACHE_BYTES: usize = 8 * 1024 * 1024;
const MAX_CACHE_ENTRIES: usize = 64;
type Failure = Box<dyn std::error::Error>;
#[derive(Default)]
struct HistoryCache {
    entries: HashMap<String, Chunk>,
    order: VecDeque<String>,
    bytes: usize,
}
impl HistoryCache {
    fn check(&mut self, db: &Connection, raw: &str) -> Result<(), Failure> {
        let Ok(value) = serde_json::from_str::<Value>(raw) else {
            return Ok(());
        };
        let Some(reference) = payload::reference(&value)? else {
            // Plain legacy payloads are opaque text, as in the Node verifier.
            if let Some(marker) = value["__tarkovstats_storage"].as_object()
                && (marker.get("magic").and_then(Value::as_str) == Some("tarkovstats-json")
                    || ["version", "codec", "sha256", "data"]
                        .iter()
                        .all(|key| marker.contains_key(*key)))
                && stats_json::decode(raw).is_none()
            {
                return Err("Arena history storage envelope failed verification".into());
            }
            return Ok(());
        };
        if !self.entries.contains_key(&reference.digest) {
            let decoded = payload::chunk(db, Schema::Main, &reference.digest)?;
            while self.entries.len() >= MAX_CACHE_ENTRIES
                || self.bytes + decoded.plain_bytes > MAX_CACHE_BYTES
            {
                let Some(old) = self.order.pop_front() else {
                    return Err("Arena history cache capacity exceeded".into());
                };
                if let Some(chunk) = self.entries.remove(&old) {
                    self.bytes -= chunk.plain_bytes;
                }
            }
            self.bytes += decoded.plain_bytes;
            self.order.push_back(reference.digest.clone());
            self.entries.insert(reference.digest.clone(), decoded);
        }
        let chunk = &self.entries[&reference.digest];
        if reference.index >= chunk.values.len() {
            return Err("Arena history reference index exceeds group".into());
        }
        Ok(())
    }
}
pub(crate) fn verify(path: &Path) -> Result<Value, Failure> {
    if !path.is_file() {
        return Err("backup verification requires an existing SQLite file".into());
    }
    let mut db = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    db.busy_timeout(Duration::from_secs(5))?;
    let tx = db.transaction()?;
    {
        let mut stmt = tx.prepare("PRAGMA quick_check")?;
        let mut rows = stmt.query([])?;
        if rows
            .next()?
            .map(|r| r.get::<_, String>(0))
            .transpose()?
            .as_deref()
            != Some("ok")
            || rows.next()?.is_some()
        {
            return Err("backup SQLite quick_check failed".into());
        }
    }
    let exists=tx.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND lower(name)='arena_mode_stats_history')",
        [],|r|r.get::<_,bool>(0))?;
    let mut checked = 0u64;
    if exists {
        let mut stmt=tx.prepare("SELECT CASE WHEN length(CAST(raw_json AS BLOB)) <= ?1 THEN raw_json ELSE NULL END FROM arena_mode_stats_history")?;
        let mut rows = stmt.query([payload::MAX_RAW as i64])?;
        let mut cache = HistoryCache::default();
        while let Some(row) = rows.next()? {
            let raw = row
                .get::<_, Option<String>>(0)?
                .ok_or("Arena history backup value is absent or exceeds its size limit")?;
            cache.check(&tx, &raw)?;
            checked += 1;
        }
    }
    Ok(json!({"quickCheck":"ok","arenaHistoryRows":checked}))
}
pub(crate) fn run() -> i32 {
    let mut args = std::env::args_os().skip(2);
    let (Some(path), None) = (args.next(), args.next()) else {
        eprintln!("verify-sqlite-backup EXISTING_SQLITE");
        return 2;
    };
    match verify(Path::new(&path)) {
        Ok(value) => {
            println!("{value}");
            0
        }
        Err(e) => {
            eprintln!("SQLite backup verification failed: {e}");
            1
        }
    }
}
