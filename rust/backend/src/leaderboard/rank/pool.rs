//! Read-only rank connections. Keep at most four idle handles and discard
//! them on any file replacement, so a restored DB never leaves stale reads.
use super::{DbError, Read, Scope, open};
use rusqlite::Connection;

#[cfg(unix)]
mod unix {
    use super::*;
    use std::{
        env, fs,
        os::unix::fs::MetadataExt,
        path::{Path, PathBuf},
        sync::Mutex,
    };

    #[derive(PartialEq, Eq)]
    struct Files(Vec<(PathBuf, u64, u64)>);
    impl Files {
        fn for_scope(scope: &Scope) -> Option<Self> {
            fn file(path: PathBuf) -> Option<(PathBuf, u64, u64)> {
                let meta = fs::metadata(&path).ok()?;
                meta.is_file().then_some((path, meta.dev(), meta.ino()))
            }
            fn location(key: &str, fallback: &str) -> PathBuf {
                env::var_os(key)
                    .filter(|s| !s.is_empty())
                    .map_or_else(|| PathBuf::from(fallback), PathBuf::from)
            }
            let mut files = vec![
                file(location("LEADERBOARD_SQLITE_PATH", "/data/leaderboards.db"))?,
                file(location("SQLITE_PATH", "/data/players.db"))?,
            ];
            if scope.mode == "pvp-season" {
                let legacy = env::var_os("PROGRESSION_DB_PATH")
                    .filter(|s| !s.is_empty())
                    .map(PathBuf::from);
                let path = env::var_os("PROGRESSION_SQLITE_PATH")
                    .filter(|s| !s.is_empty())
                    .map(PathBuf::from)
                    .or(legacy)
                    .unwrap_or_else(|| Path::new("/data/progression.db").to_owned());
                files.push(file(path)?);
            }
            Some(Self(files))
        }
    }

    static POOL: Mutex<Vec<(Files, Connection)>> = Mutex::new(Vec::new());
    pub(super) fn with_db(
        scope: &Scope,
        run: impl FnOnce(&Connection) -> Result<Read, DbError>,
    ) -> Result<Read, DbError> {
        let Some(files) = Files::for_scope(scope) else {
            // Non-files, e.g. SQLite URI paths used by local workflows, may
            // still be opened but are never kept after this request.
            return super::read_once(scope, run);
        };
        let db = POOL
            .lock()
            .ok()
            .and_then(|mut pool| {
                pool.retain(|(existing, _)| {
                    existing.0.len() != files.0.len() || *existing == files
                });
                let take = pool.iter().position(|(existing, _)| *existing == files)?;
                Some(pool.swap_remove(take).1)
            })
            .map_or_else(|| open(scope), Ok);
        let Ok(db) = db else {
            return Ok(Read::NotPublished);
        };
        let result = run(&db);
        if Files::for_scope(scope).as_ref() != Some(&files) {
            return Ok(Read::TemporarilyUnavailable);
        }
        if result.is_ok()
            && let Ok(mut pool) = POOL.lock()
            && pool.len() < 4
        {
            pool.push((files, db));
        }
        result
    }
}

fn read_once(
    scope: &Scope,
    run: impl FnOnce(&Connection) -> Result<Read, DbError>,
) -> Result<Read, DbError> {
    match open(scope) {
        Ok(db) => run(&db),
        Err(_) => Ok(Read::NotPublished),
    }
}
pub(super) fn with_db(
    scope: &Scope,
    run: impl FnOnce(&Connection) -> Result<Read, DbError>,
) -> Result<Read, DbError> {
    #[cfg(unix)]
    {
        unix::with_db(scope, run)
    }
    #[cfg(not(unix))]
    {
        read_once(scope, run)
    }
}
