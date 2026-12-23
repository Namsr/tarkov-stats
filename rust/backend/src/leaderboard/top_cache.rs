//! Small, restore-safe memo for the ordinary public PvP/PvE top-500 pages.
//! Never cache personalized/alternate-sort/seasonal requests or publication
//! metadata. A single worker owns one idle read-only connection and two slots.
use super::{DbError, PageRead, Publication, ReadError, Scope, open, read_after_movement, read_db};
use rusqlite::Connection;
use serde_json::Value;
use std::io;

const MAX_PAGE_BYTES: usize = 384 * 1024;
const MAX_BAN_ORDINALS: usize = 4096;

pub(super) fn eligible(scope: &Scope, sort: &str, ascending: bool, limit: usize) -> bool {
    cfg!(unix)
        && matches!(scope.mode.as_str(), "regular" | "pve")
        && sort == "primary"
        && !ascending
        && limit == 500
}

#[cfg(unix)]
fn same_files(db: &Connection) -> bool {
    [rusqlite::DEFAULT_NAME, Some("players_db")]
        .into_iter()
        .all(|schema| {
            let mut moved = 1;
            db.file_control(schema, rusqlite::FileControl::HasMoved(&mut moved))
                .is_ok()
                && moved == 0
        })
}

#[cfg(not(unix))]
fn same_files(_: &Connection) -> bool {
    false
}

pub(super) fn data_version(db: &Connection) -> Option<i64> {
    db.pragma_query_value(None, "data_version", |row| row.get(0))
        .ok()
}

#[derive(PartialEq, Eq)]
pub(super) struct Key {
    version: i64,
    generation: i64,
    generated: i64,
    formula: i64,
    ranked: i64,
    bans: Vec<i64>,
}
impl Key {
    pub(super) fn new(
        version: i64,
        publication: &Publication,
        ranked: i64,
        bans: &[i64],
    ) -> Option<Self> {
        (bans.len() <= MAX_BAN_ORDINALS).then(|| Self {
            version,
            generation: publication.generation,
            generated: publication.generated,
            formula: publication.version,
            ranked,
            bans: bans.to_vec(),
        })
    }

    pub(super) fn current(&self, db: &Connection) -> bool {
        data_version(db) == Some(self.version)
    }
}

struct Entry {
    key: Key,
    top: Vec<Value>,
}

#[derive(Default)]
pub(super) struct Cache {
    slots: [Option<Entry>; 2],
}
impl Cache {
    fn slot(mode: &str) -> Option<usize> {
        match mode {
            "regular" => Some(0),
            "pve" => Some(1),
            _ => None,
        }
    }

    pub(super) fn get(&self, mode: &str, key: &Key) -> Option<Vec<Value>> {
        let entry = self.slots[Self::slot(mode)?].as_ref()?;
        (entry.key == *key).then(|| entry.top.clone())
    }

    pub(super) fn put(&mut self, mode: &str, key: Key, top: &[Value]) {
        let Some(slot) = Self::slot(mode) else {
            return;
        };
        // Count encoded bytes without allocating a second serialized page.
        // Over-budget results still go to the caller but are not retained.
        struct Budget(usize);
        impl io::Write for Budget {
            fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
                self.0 = self
                    .0
                    .checked_add(bytes.len())
                    .filter(|n| *n <= MAX_PAGE_BYTES)
                    .ok_or_else(|| io::Error::other("page too large for cache"))?;
                Ok(bytes.len())
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        self.slots[slot] = None;
        if serde_json::to_writer(Budget(0), top).is_ok() {
            self.slots[slot] = Some(Entry {
                key,
                top: top.to_vec(),
            });
        }
    }

    fn clear(&mut self) {
        self.slots = [None, None];
    }
}

#[derive(Default)]
pub(super) struct DefaultPages {
    db: Option<Connection>,
    cache: Cache,
}
impl DefaultPages {
    pub(super) fn read(&mut self, scope: &Scope) -> Result<Option<Value>, ReadError> {
        let mut existing = self.db.take();
        if existing.as_ref().is_some_and(|db| !same_files(db)) {
            existing = None;
            self.cache.clear();
        }
        let db = match existing {
            Some(db) => db,
            None => {
                self.cache.clear();
                open(scope).map_err(|_| ReadError::Runtime)?
            }
        };
        let can_reuse = same_files(&db);
        let run = |result: Result<Option<Value>, DbError>| {
            result.map_err(|error| {
                eprintln!("leaderboard read failed: {error}");
                ReadError::Read
            })
        };
        if !can_reuse {
            // Unsupported VFS: use the original single-request reader, never
            // cache a page or keep a handle with unverified file identity.
            return run(read_after_movement(|| {
                read_db(&db, scope, "primary", false, 500, None)
            }));
        }
        let result = read_after_movement(|| {
            if !same_files(&db) {
                return Ok(PageRead::Moved);
            }
            read_db(&db, scope, "primary", false, 500, Some(&mut self.cache))
        });
        if !same_files(&db) {
            self.cache.clear();
            // The old handle cannot observe a file replaced during this read.
            // Reopen for one fresh ordinary read, preserving bounded retry.
            drop(db);
            return super::read(scope, "primary", false, 500);
        }
        if result.is_ok() {
            self.db = Some(db);
        } else {
            self.cache.clear();
        }
        run(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn key(generated: i64, version: i64, bans: Vec<i64>) -> Key {
        Key {
            version,
            generation: 1,
            generated,
            formula: 2,
            ranked: 20,
            bans,
        }
    }

    #[test]
    fn exact_key_scope_and_byte_budget() {
        let mut cache = Cache::default();
        let top = vec![json!({"aid":1})];
        cache.put("regular", key(10, 1, vec![2]), &top);
        assert_eq!(
            cache.get("regular", &key(10, 1, vec![2])),
            Some(top.clone())
        );
        assert!(cache.get("regular", &key(11, 1, vec![2])).is_none());
        assert!(cache.get("regular", &key(10, 2, vec![2])).is_none());
        assert!(cache.get("regular", &key(10, 1, vec![3])).is_none());
        assert!(cache.get("pve", &key(10, 1, vec![2])).is_none());
        cache.put("pve", key(10, 1, vec![2]), &top);
        cache.put(
            "regular",
            key(12, 1, vec![]),
            &[json!("x".repeat(MAX_PAGE_BYTES))],
        );
        assert!(cache.get("regular", &key(12, 1, vec![])).is_none());
        assert_eq!(cache.get("pve", &key(10, 1, vec![2])), Some(top));
    }
}
