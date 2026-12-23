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

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Identity {
    Same,
    Unsupported,
    Failed,
    Moved,
}

impl Identity {
    fn combine(self, other: Self) -> Self {
        // A known replacement must never be hidden by an unsupported VFS
        // or a failed check on the other attached database.
        match (self, other) {
            (Self::Moved, _) | (_, Self::Moved) => Self::Moved,
            (Self::Failed, _) | (_, Self::Failed) => Self::Failed,
            (Self::Unsupported, _) | (_, Self::Unsupported) => Self::Unsupported,
            _ => Self::Same,
        }
    }

    fn invalid(self) -> bool {
        matches!(self, Self::Moved | Self::Failed)
    }
}

#[cfg(unix)]
fn file_identity(db: &Connection, rank: &str, players: &str) -> Identity {
    let control = [rusqlite::DEFAULT_NAME, Some("players_db")]
        .into_iter()
        .map(|schema| {
            let mut moved = 1;
            match db.file_control(schema, rusqlite::FileControl::HasMoved(&mut moved)) {
                Ok(()) if moved == 0 => Identity::Same,
                Ok(()) => Identity::Moved,
                Err(rusqlite::Error::SqliteFailure(error, _))
                    if error.extended_code == rusqlite::ffi::SQLITE_NOTFOUND =>
                {
                    Identity::Unsupported
                }
                Err(_) => Identity::Failed,
            }
        })
        .fold(Identity::Same, Identity::combine);
    if control.invalid() {
        return control;
    }
    // SQLite resolves symlinks at open time. HAS_MOVED alone would miss a
    // configured symlink switched to another still-existing database.
    let attached = db
        .prepare_cached("SELECT file FROM pragma_database_list WHERE name='players_db'")
        .and_then(|mut s| s.query_row([], |r| r.get::<_, String>(0)));
    control
        .combine(path_identity(rank, db.path().unwrap_or_default()))
        .combine(match attached {
            Ok(path) => path_identity(players, &path),
            Err(_) => Identity::Failed,
        })
}

#[cfg(unix)]
fn path_identity(configured: &str, opened: &str) -> Identity {
    use std::os::unix::fs::MetadataExt;
    // Do not guess URI decoding rules. A fresh, noncached descriptor is safe
    // with an unsupported path format; known HAS_MOVED still takes priority.
    if configured.starts_with("file:") {
        return Identity::Unsupported;
    }
    match (std::fs::metadata(configured), std::fs::metadata(opened)) {
        (Ok(a), Ok(b)) if (a.dev(), a.ino()) == (b.dev(), b.ino()) => Identity::Same,
        (Ok(_), Ok(_)) => Identity::Moved,
        _ => Identity::Failed,
    }
}

#[cfg(not(unix))]
fn file_identity(_: &Connection, _: &str, _: &str) -> Identity {
    Identity::Unsupported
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
        let rank = super::leaderboard_path();
        let players = super::players_path();
        self.read_with(
            || open(scope),
            |db| file_identity(db, &rank, &players),
            |db, cache| read_db(db, scope, "primary", false, 500, cache),
        )
    }

    fn read_with(
        &mut self,
        mut connect: impl FnMut() -> rusqlite::Result<Connection>,
        mut identity: impl FnMut(&Connection) -> Identity,
        mut query: impl FnMut(&Connection, Option<&mut Cache>) -> Result<PageRead, DbError>,
    ) -> Result<Option<Value>, ReadError> {
        let mut existing = self.db.take();
        // One bounded reopen after movement; never fall back to an already
        // displaced descriptor. Even a fresh open can race a replacement.
        for _ in 0..2 {
            let (db, reused) = match existing.take() {
                Some(db) => (db, true),
                None => {
                    self.cache.clear();
                    (connect().map_err(|_| ReadError::Runtime)?, false)
                }
            };
            let initial = identity(&db);
            if initial.invalid() || (reused && initial != Identity::Same) {
                self.cache.clear();
                continue;
            }

            // Only a genuinely unsupported VFS may use the uncached path,
            // and then only with a fresh, single-request connection.
            let keep = initial == Identity::Same;
            let mut invalid = false;
            let result = read_after_movement(|| {
                let found = identity(&db);
                if found.invalid() || (keep && found != Identity::Same) {
                    invalid = true;
                }
                if invalid {
                    return Ok(PageRead::Moved);
                }
                query(&db, keep.then_some(&mut self.cache))
            });
            let final_identity = identity(&db);
            if invalid || final_identity.invalid() || (keep && final_identity != Identity::Same) {
                self.cache.clear();
                continue;
            }

            if keep && result.is_ok() {
                self.db = Some(db);
            } else {
                self.cache.clear();
            }
            return result.map_err(|error| {
                eprintln!("leaderboard read failed: {error}");
                ReadError::Read
            });
        }
        Err(ReadError::Read)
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
    fn moved_overrides_unsupported_and_failed_identity() {
        assert_eq!(
            Identity::Moved.combine(Identity::Unsupported),
            Identity::Moved
        );
        assert_eq!(
            Identity::Unsupported.combine(Identity::Moved),
            Identity::Moved
        );
        assert_eq!(
            Identity::Failed.combine(Identity::Unsupported),
            Identity::Failed
        );
        assert_eq!(
            Identity::Same.combine(Identity::Unsupported),
            Identity::Unsupported
        );
    }

    #[cfg(unix)]
    #[test]
    fn file_replacement_between_identity_checks_reopens_instead_of_reading_old_page() {
        use std::{cell::Cell, path::Path};
        let root = std::env::temp_dir().join(format!(
            "leaderboard-replacement-{}-{}",
            std::process::id(),
            crate::now_ms()
        ));
        std::fs::create_dir(&root).unwrap();
        let rank = root.join("rank.db");
        let replacement = root.join("rank.new");
        let players = root.join("players.db");
        let create = |path: &Path, marker| {
            let db = Connection::open(path).unwrap();
            db.execute_batch("CREATE TABLE marker(value INTEGER)")
                .unwrap();
            db.execute("INSERT INTO marker VALUES(?1)", [marker])
                .unwrap();
        };
        create(&rank, 1);
        create(&replacement, 2);
        create(&players, 9);
        let connect = || {
            let db =
                Connection::open_with_flags(&rank, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
            db.execute(
                "ATTACH DATABASE ? AS players_db",
                [players.to_str().unwrap()],
            )?;
            Ok(db)
        };
        let mut pages = DefaultPages {
            db: Some(connect().unwrap()),
            cache: Cache::default(),
        };
        let checks = Cell::new(0);
        let queries = Cell::new(0);
        let result = pages
            .read_with(
                connect,
                |db| {
                    let found =
                        file_identity(db, rank.to_str().unwrap(), players.to_str().unwrap());
                    let check = checks.get();
                    checks.set(check + 1);
                    if check == 0 {
                        assert_eq!(found, Identity::Same);
                        std::fs::rename(&replacement, &rank).unwrap();
                        assert_eq!(
                            file_identity(db, rank.to_str().unwrap(), players.to_str().unwrap()),
                            Identity::Moved
                        );
                    }
                    found
                },
                |db, _| {
                    queries.set(queries.get() + 1);
                    let marker: i64 = db.query_row("SELECT value FROM marker", [], |r| r.get(0))?;
                    Ok(PageRead::Ready(json!(marker)))
                },
            )
            .unwrap();
        assert_eq!(result, Some(json!(2)));
        assert_eq!(queries.get(), 1, "never query the known displaced database");
        assert!(pages.db.is_some());
        drop(pages);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn switched_symlink_is_detected_even_when_sqlite_original_inode_remains() {
        use std::os::unix::fs::symlink;
        let root = std::env::temp_dir().join(format!(
            "leaderboard-symlink-{}-{}",
            std::process::id(),
            crate::now_ms()
        ));
        std::fs::create_dir(&root).unwrap();
        let rank_a = root.join("rank-a.db");
        let rank_b = root.join("rank-b.db");
        let rank = root.join("rank.db");
        let players = root.join("players.db");
        let players_a = root.join("first-players.db");
        let players_b = root.join("second-players.db");
        for (path, value) in [(&rank_a, 1), (&rank_b, 2), (&players_a, 3), (&players_b, 4)] {
            let db = Connection::open(path).unwrap();
            db.execute_batch("CREATE TABLE marker(value INTEGER)")
                .unwrap();
            db.execute("INSERT INTO marker VALUES(?1)", [value])
                .unwrap();
        }
        symlink(&rank_a, &rank).unwrap();
        symlink(&players_a, &players).unwrap();
        let db =
            Connection::open_with_flags(&rank, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
        db.execute(
            "ATTACH DATABASE ? AS players_db",
            [players.to_str().unwrap()],
        )
        .unwrap();
        let check =
            |db: &Connection| file_identity(db, rank.to_str().unwrap(), players.to_str().unwrap());
        assert_eq!(check(&db), Identity::Same);
        std::fs::remove_file(&players).unwrap();
        symlink(&players_b, &players).unwrap();
        assert_eq!(check(&db), Identity::Moved);
        drop(db);
        let db =
            Connection::open_with_flags(&rank, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
        db.execute(
            "ATTACH DATABASE ? AS players_db",
            [players.to_str().unwrap()],
        )
        .unwrap();
        assert_eq!(check(&db), Identity::Same);
        std::fs::remove_file(&rank).unwrap();
        symlink(&rank_b, &rank).unwrap();
        assert_eq!(check(&db), Identity::Moved);
        drop(db);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn unsupported_identity_uses_only_fresh_uncached_reader() {
        use std::cell::Cell;
        let mut pages = DefaultPages {
            db: Some(Connection::open_in_memory().unwrap()),
            cache: Cache::default(),
        };
        let opens = Cell::new(0);
        let result = pages
            .read_with(
                || {
                    opens.set(opens.get() + 1);
                    Connection::open_in_memory()
                },
                |_| Identity::Unsupported,
                |_, cache| {
                    assert!(cache.is_none());
                    Ok(PageRead::Ready(json!(1)))
                },
            )
            .unwrap();
        assert_eq!(result, Some(json!(1)));
        assert_eq!(opens.get(), 1);
        assert!(pages.db.is_none());
    }

    #[test]
    fn repeated_confirmed_movement_fails_closed_without_querying_or_fallback() {
        use std::cell::Cell;
        let mut pages = DefaultPages::default();
        let opens = Cell::new(0);
        let result = pages.read_with(
            || {
                opens.set(opens.get() + 1);
                Connection::open_in_memory()
            },
            |_| Identity::Moved,
            |_, _| panic!("must not read any known displaced database"),
        );
        assert!(matches!(result, Err(ReadError::Read)));
        assert_eq!(opens.get(), 2);
        assert!(pages.db.is_none());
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
