use rusqlite::{Connection, OpenFlags, OptionalExtension, params};
use serde_json::Value;
use std::{env, sync::mpsc, thread};
use tokio::sync::oneshot;

const SCHEMA: &str = "CREATE TABLE IF NOT EXISTS statistics_response_cache(cache_key TEXT PRIMARY KEY,payload_json TEXT NOT NULL,generated_at INTEGER NOT NULL,payload_bytes INTEGER NOT NULL)";
enum Command {
    Read(String, oneshot::Sender<Option<Value>>),
    Write(String, Value, i64, oneshot::Sender<()>),
    Event(Value),
    ArenaVersion(oneshot::Sender<u64>),
    Publication(String, i64, oneshot::Sender<Option<Publication>>),
}
#[derive(Clone, Debug)]
pub struct Publication {
    pub generation: f64,
    pub generated_at: f64,
    pub stale: bool,
    pub payload: Value,
}
#[derive(Clone)]
pub struct Storage {
    sender: mpsc::SyncSender<Command>,
}
struct State {
    cache_path: String,
    players_path: String,
    players: Option<Connection>,
    analytics_path: String,
    enabled: bool,
    reader: Option<Connection>,
    writer: Option<Connection>,
    analytics: Option<Connection>,
}
// The Rust writer owns only request events. The Next analytics reader initializes
// the remaining admin tables when needed. Never switch an existing journal mode.
fn initialize_analytics(db: &Connection) -> rusqlite::Result<()> {
    let journal: String = db.pragma_query_value(None, "journal_mode", |row| row.get(0))?;
    if !journal.eq_ignore_ascii_case("delete") {
        return Err(rusqlite::Error::InvalidQuery);
    }
    db.execute_batch("SAVEPOINT rust_request_events")?;
    let result = (|| {
        db.execute_batch("CREATE TABLE IF NOT EXISTS request_events(id INTEGER PRIMARY KEY,occurred_at INTEGER NOT NULL,host TEXT,operation TEXT NOT NULL,aid INTEGER,nickname TEXT,mode TEXT,cycle_id TEXT,outcome TEXT NOT NULL,status INTEGER NOT NULL,force INTEGER,source TEXT,cache TEXT,storage TEXT,failure_stage TEXT,error_code TEXT,latency_ms INTEGER NOT NULL,profile_ms INTEGER,baseline_ms INTEGER,metadata_ms INTEGER,mastery_ms INTEGER,cohort_ms INTEGER,risk_ms INTEGER,store_read_ms INTEGER,store_write_ms INTEGER,averages_ms INTEGER); CREATE INDEX IF NOT EXISTS idx_request_events_time ON request_events(occurred_at); CREATE INDEX IF NOT EXISTS idx_request_events_account ON request_events(aid,occurred_at DESC); CREATE INDEX IF NOT EXISTS idx_request_events_operation_time ON request_events(operation,occurred_at); CREATE INDEX IF NOT EXISTS idx_request_events_operation_mode_time ON request_events(operation,mode,occurred_at);")?;
        let columns: std::collections::HashSet<String> = db
            .prepare("PRAGMA table_info(request_events)")?
            .query_map([], |row| row.get(1))?
            .collect::<rusqlite::Result<_>>()?;
        for (name, kind) in [
            ("storage", "TEXT"),
            ("failure_stage", "TEXT"),
            ("error_code", "TEXT"),
            ("profile_ms", "INTEGER"),
            ("baseline_ms", "INTEGER"),
            ("metadata_ms", "INTEGER"),
            ("mastery_ms", "INTEGER"),
            ("cohort_ms", "INTEGER"),
            ("risk_ms", "INTEGER"),
            ("store_read_ms", "INTEGER"),
            ("store_write_ms", "INTEGER"),
            ("averages_ms", "INTEGER"),
            ("queue_ms", "INTEGER"),
            ("achievements_ms", "INTEGER"),
            ("store_open_ms", "INTEGER"),
            ("worker_ms", "INTEGER"),
            ("seasonal_ms", "INTEGER"),
            ("levels_ms", "INTEGER"),
            ("parse_ms", "INTEGER"),
            ("bucket_aggregate_ms", "INTEGER"),
            ("range_bounds_ms", "INTEGER"),
            ("request_id", "TEXT"),
        ] {
            if !columns.contains(name) {
                db.execute_batch(&format!(
                    "ALTER TABLE request_events ADD COLUMN {name} {kind}"
                ))?;
            }
        }
        Ok(())
    })();
    if result.is_err() {
        let _ = db.execute_batch("ROLLBACK TO rust_request_events; RELEASE rust_request_events");
        return result;
    }
    db.execute_batch("RELEASE rust_request_events")
}
impl State {
    fn from_env() -> Self {
        Self {
            cache_path: env::var("AVERAGE_PUBLICATION_SQLITE_PATH")
                .ok()
                .filter(|path| !path.is_empty())
                .unwrap_or_else(|| "/data/average-publications.db".into()),
            players_path: env::var("SQLITE_PATH")
                .ok()
                .filter(|p| !p.is_empty())
                .unwrap_or_else(|| "/data/players.db".into()),
            players: None,
            analytics_path: env::var("ADMIN_ANALYTICS_SQLITE_PATH")
                .ok()
                .filter(|path| !path.is_empty())
                .unwrap_or_else(|| "/data/admin-analytics.db".into()),
            enabled: env::var("SQLITE_PATH").is_ok_and(|p| !p.is_empty())
                && (env::var("NODE_ENV").as_deref() == Ok("production")
                    || env::var("AVERAGE_PUBLICATIONS_ENABLED").as_deref() == Ok("true")),
            reader: None,
            writer: None,
            analytics: None,
        }
    }
    fn cache(&mut self, write: bool) -> rusqlite::Result<&mut Connection> {
        let slot = if write {
            &mut self.writer
        } else {
            &mut self.reader
        };
        if slot.is_none() {
            let flags = if write {
                OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_CREATE
            } else {
                OpenFlags::SQLITE_OPEN_READ_ONLY
            };
            let db = Connection::open_with_flags(
                &self.cache_path,
                flags | OpenFlags::SQLITE_OPEN_NO_MUTEX,
            )?;
            db.busy_timeout(std::time::Duration::from_millis(100))?;
            if write {
                db.execute_batch(&format!("PRAGMA journal_mode=WAL;{SCHEMA}"))?;
            }
            *slot = Some(db);
        }
        Ok(slot.as_mut().unwrap())
    }
    fn read(&mut self, key: &str) -> Option<Value> {
        if !self.enabled {
            return None;
        }
        let db = self.cache(false).ok()?;
        let value:Option<String>=db.prepare_cached("SELECT payload_json FROM statistics_response_cache WHERE cache_key=? AND payload_bytes<=1048576 AND length(CAST(payload_json AS BLOB))<=1048576").ok()?.query_row([key],|row|row.get(0)).optional().ok()?;
        value.and_then(|value| serde_json::from_str(&value).ok())
    }
    fn write(&mut self, key: &str, value: &Value, generated_at: i64) -> rusqlite::Result<()> {
        if !self.enabled {
            return Ok(());
        }
        let text = serde_json::to_string(value).expect("JSON value serialization");
        if text.len() > 1024 * 1024 {
            return Ok(());
        }
        let db = self.cache(true)?;
        db.prepare_cached("INSERT INTO statistics_response_cache(cache_key,payload_json,generated_at,payload_bytes)VALUES(?,?,?,?)ON CONFLICT(cache_key)DO UPDATE SET payload_json=excluded.payload_json,generated_at=excluded.generated_at,payload_bytes=excluded.payload_bytes WHERE excluded.generated_at>=statistics_response_cache.generated_at")?.execute(params![key,text,generated_at,text.len() as i64])?;
        db.execute("DELETE FROM statistics_response_cache WHERE cache_key IN(SELECT cache_key FROM(SELECT cache_key,ROW_NUMBER()OVER(ORDER BY generated_at DESC,cache_key)AS position,SUM(payload_bytes)OVER(ORDER BY generated_at DESC,cache_key)AS bytes FROM statistics_response_cache)WHERE position>4096 OR bytes>67108864)",[])?;
        Ok(())
    }
    fn arena_version(&mut self) -> u64 {
        if self.players.is_none() {
            let Ok(db) = Connection::open_with_flags(
                &self.players_path,
                OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
            ) else {
                return 0;
            };
            if db
                .busy_timeout(std::time::Duration::from_millis(100))
                .is_err()
            {
                return 0;
            }
            self.players = Some(db);
        }
        self.players
            .as_ref()
            .unwrap()
            .prepare_cached(
                "SELECT value FROM arena_profile_sync_meta WHERE key='dynamic_cache_version'",
            )
            .ok()
            .and_then(|mut stmt| {
                stmt.query_row([], |row| Ok(sql_number(row.get_ref(0)?)))
                    .optional()
                    .ok()
                    .flatten()
                    .flatten()
            })
            .filter(|n| *n >= 0.0 && *n <= 9007199254740991.0 && n.fract() == 0.0)
            .map_or(0, |n| n as u64)
    }
    fn publication(&mut self, variant: &str, now: i64) -> Option<Publication> {
        let db = self.cache(false).ok()?;
        let row=db.prepare_cached("SELECT p.generation,p.generated_at,p.payload_json,s.last_error FROM average_publication_current c JOIN average_publication_payloads p ON p.scope=c.scope AND p.generation=c.generation LEFT JOIN average_publication_state s ON s.scope=c.scope WHERE c.scope='arena' AND p.variant=? AND length(CAST(p.payload_json AS BLOB))<=1048576").ok()?.query_row([variant],|row|{
            // node:sqlite's default decoder rejects unsafe INTEGERs even in
            // selected columns which the caller later ignores (last_error).
            for index in 0..4 {
                if let rusqlite::types::ValueRef::Integer(n)=row.get_ref(index)?
                    && !(-9007199254740991..=9007199254740991).contains(&n) {
                    return Err(rusqlite::Error::IntegralValueOutOfRange(index,n));
                }
            }
            Ok((sql_number(row.get_ref(0)?),sql_number(row.get_ref(1)?),row.get::<_,String>(2)?,!matches!(row.get_ref(3)?,rusqlite::types::ValueRef::Null)))
        }).optional().ok()??;
        let (Some(generation), Some(generated_at)) = (row.0, row.1) else {
            return None;
        };
        let payload: Value = serde_json::from_str(&row.2).ok()?;
        if payload.is_null() {
            return None;
        }
        Some(Publication {
            generation,
            generated_at,
            stale: now as f64 - generated_at > 23_400_000.0 || row.3,
            payload,
        })
    }
    fn event(&mut self, event: &Value) -> rusqlite::Result<()> {
        if self.analytics.is_none() {
            let db = Connection::open_with_flags(
                &self.analytics_path,
                OpenFlags::SQLITE_OPEN_READ_WRITE
                    | OpenFlags::SQLITE_OPEN_CREATE
                    | OpenFlags::SQLITE_OPEN_NO_MUTEX,
            )?;
            db.busy_timeout(std::time::Duration::from_millis(100))?;
            initialize_analytics(&db)?;
            self.analytics = Some(db);
        }
        let db = self.analytics.as_mut().unwrap();
        let text = |key: &str| event.get(key).and_then(Value::as_str);
        let number = |key: &str| event.get(key).and_then(Value::as_i64);
        let operation = text("operation").unwrap_or("average_cohort");
        let mode = text("mode").or_else(|| (operation == "average_cohort").then_some("seasonal"));
        if operation == "player_search" {
            db.prepare_cached("INSERT INTO request_events(occurred_at,host,operation,aid,nickname,mode,outcome,status,source,failure_stage,error_code,latency_ms)VALUES(?,?,?,?,?,?,?,?,?,?,?,?)")?.execute(params![number("at"),text("host"),operation,number("aid"),text("nickname"),mode,text("outcome"),number("status"),text("source"),text("failure_stage"),text("error_code"),number("total_ms")])?;
        } else {
            db.prepare_cached("INSERT INTO request_events(occurred_at,host,operation,aid,mode,cycle_id,outcome,status,source,cache,storage,failure_stage,error_code,latency_ms,cohort_ms,queue_ms,worker_ms,request_id,averages_ms)VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)")?.execute(params![number("at"),text("host"),operation,number("aid"),mode,text("cycle"),text("outcome"),number("status"),text("source"),text("cache"),text("storage"),text("failure_stage"),text("error_code"),number("total_ms"),number("cohort_ms"),number("queue_ms"),number("worker_ms"),text("request_id"),number("averages_ms")])?;
        }
        Ok(())
    }
}
impl Storage {
    pub fn start() -> Self {
        let (sender, receiver) = mpsc::sync_channel(128);
        thread::Builder::new()
            .name("rust-api-storage".into())
            .spawn(move || {
                let mut state = State::from_env();
                let mut retry_analytics = std::time::Instant::now();
                while let Ok(command) = receiver.recv() {
                    match command {
                        Command::Read(key, reply) => {
                            let _ = reply.send(state.read(&key));
                        }
                        Command::Write(key, value, at, reply) => {
                            if state.write(&key, &value, at).is_err() {
                                eprintln!("Rust statistics cache write unavailable");
                            }
                            let _ = reply.send(());
                        }
                        Command::ArenaVersion(reply) => {
                            let _ = reply.send(state.arena_version());
                        }
                        Command::Publication(variant, now, reply) => {
                            let _ = reply.send(state.publication(&variant, now));
                        }
                        Command::Event(event) => {
                            if std::time::Instant::now() >= retry_analytics
                                && state.event(&event).is_err()
                            {
                                eprintln!("Rust analytics write unavailable");
                                retry_analytics =
                                    std::time::Instant::now() + std::time::Duration::from_secs(5);
                            }
                        }
                    }
                }
            })
            .expect("storage thread must start");
        Self { sender }
    }
    pub async fn read(&self, key: String) -> Option<Value> {
        let (reply, answer) = oneshot::channel();
        self.sender.try_send(Command::Read(key, reply)).ok()?;
        answer.await.ok().flatten()
    }
    pub async fn write(&self, key: String, value: Value, at: i64) {
        let (reply, answer) = oneshot::channel();
        if self
            .sender
            .try_send(Command::Write(key, value, at, reply))
            .is_ok()
        {
            let _ = answer.await;
        }
    }
    pub async fn arena_version(&self) -> u64 {
        let (reply, answer) = oneshot::channel();
        if self.sender.try_send(Command::ArenaVersion(reply)).is_err() {
            return 0;
        }
        answer.await.unwrap_or(0)
    }
    pub async fn publication(&self, variant: String, now: i64) -> Option<Publication> {
        let (reply, answer) = oneshot::channel();
        self.sender
            .try_send(Command::Publication(variant, now, reply))
            .ok()?;
        answer.await.ok().flatten()
    }
    pub fn event(&self, event: Value) {
        if self.sender.try_send(Command::Event(event)).is_err() {
            eprintln!("Rust analytics queue full");
        }
    }
}

fn sql_number(value: rusqlite::types::ValueRef<'_>) -> Option<f64> {
    use rusqlite::types::ValueRef;
    match value {
        ValueRef::Null => Some(0.0),
        ValueRef::Integer(n) => Some(n as f64),
        ValueRef::Real(n) => n.is_finite().then_some(n),
        ValueRef::Text(text) => crate::arena::number(std::str::from_utf8(text).ok()?),
        ValueRef::Blob([]) => Some(0.0),
        ValueRef::Blob([n]) => Some(*n as f64),
        _ => None,
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    fn state() -> State {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let path = env::temp_dir().join(format!(
            "rust-api-cache-{}-{}-{}.db",
            std::process::id(),
            crate::now_ms(),
            NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        State {
            cache_path: path.to_string_lossy().into(),
            players_path: path.to_string_lossy().into(),
            players: None,
            analytics_path: String::new(),
            enabled: true,
            reader: None,
            writer: None,
            analytics: None,
        }
    }
    #[test]
    fn durable_cache_never_replaces_a_newer_generation() {
        let mut state = state();
        assert!(state.read("one").is_none());
        state
            .write("one", &serde_json::json!({"saved":2}), 200)
            .unwrap();
        state
            .write("one", &serde_json::json!({"saved":1}), 100)
            .unwrap();
        assert_eq!(state.read("one"), Some(serde_json::json!({"saved":2})));
        let path = state.cache_path.clone();
        drop(state);
        let _ = std::fs::remove_file(path);
    }
    #[test]
    fn oversized_payload_does_not_create_a_cache_database() {
        let mut state = state();
        state
            .write("large", &Value::String("x".repeat(1024 * 1024)), 1)
            .unwrap();
        assert!(!std::path::Path::new(&state.cache_path).exists());
    }
    #[test]
    fn analytics_insert_keeps_request_identity_and_phase_columns() {
        let mut state = state();
        state.analytics_path = state.cache_path.clone();
        let db = Connection::open(&state.analytics_path).unwrap();
        db.execute_batch("CREATE TABLE request_events(occurred_at INTEGER NOT NULL,host TEXT,operation TEXT,aid INTEGER,mode TEXT,cycle_id TEXT,outcome TEXT,status INTEGER,source TEXT,cache TEXT,storage TEXT,failure_stage TEXT,error_code TEXT,latency_ms INTEGER,cohort_ms INTEGER,queue_ms INTEGER,worker_ms INTEGER,request_id TEXT,averages_ms INTEGER)").unwrap();
        state.event(&serde_json::json!({"at":100,"aid":12,"cycle":"s1","outcome":"success","status":200,"source":"stored","cache":"miss","storage":"sqlite","total_ms":30,"cohort_ms":25,"queue_ms":5,"worker_ms":20})).unwrap();
        let row = db
            .query_row(
                "SELECT operation,aid,mode,cycle_id,queue_ms,worker_ms FROM request_events",
                [],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, i64>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, String>(3)?,
                        row.get::<_, i64>(4)?,
                        row.get::<_, i64>(5)?,
                    ))
                },
            )
            .unwrap();
        assert_eq!(
            row,
            (
                "average_cohort".into(),
                12,
                "seasonal".into(),
                "s1".into(),
                5,
                20
            )
        );
        state.event(&serde_json::json!({"at":200,"operation":"average","mode":"arena","host":"tarkovstats.ru","outcome":"success","status":200,"total_ms":10,"averages_ms":7})).unwrap();
        let row: (String, String, String, i64) = db
            .query_row(
                "SELECT operation,mode,host,averages_ms FROM request_events WHERE occurred_at=200",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .unwrap();
        assert_eq!(
            row,
            ("average".into(), "arena".into(), "tarkovstats.ru".into(), 7)
        );
        let path = state.analytics_path.clone();
        drop(state);
        drop(db);
        let _ = std::fs::remove_file(path);
    }
    #[test]
    fn analytics_initializes_missing_database_and_records_search_identity() {
        let mut state = state();
        state.analytics_path = state.cache_path.clone();
        assert!(!std::path::Path::new(&state.analytics_path).exists());
        state.event(&serde_json::json!({"at":1,"operation":"player_search","aid":42,"nickname":"Exact","outcome":"success","status":200,"source":"index","total_ms":2})).unwrap();
        let row: (i64, String, String) = state
            .analytics
            .as_ref()
            .unwrap()
            .query_row("SELECT aid,nickname,source FROM request_events", [], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?))
            })
            .unwrap();
        assert_eq!(row, (42, "Exact".into(), "index".into()));
        let path = state.analytics_path.clone();
        drop(state);
        std::fs::remove_file(path).unwrap();
    }
    #[test]
    fn analytics_writer_preserves_old_events_until_next_owner_backfills() {
        let mut state = state();
        state.analytics_path = state.cache_path.clone();
        let db = Connection::open(&state.analytics_path).unwrap();
        initialize_analytics(&db).unwrap();
        db.execute_batch("CREATE TABLE sentinel(value TEXT); INSERT INTO sentinel VALUES('keep'); INSERT INTO request_events(occurred_at,operation,outcome,status,latency_ms)VALUES(1,'old','success',200,0)").unwrap();
        state.event(&serde_json::json!({"at":crate::now_ms(),"operation":"player_search","outcome":"success","status":200,"total_ms":1})).unwrap();
        assert_eq!(
            db.query_row(
                "SELECT COUNT(*) FROM request_events WHERE operation='old'",
                [],
                |r| r.get::<_, i64>(0)
            )
            .unwrap(),
            1
        );
        assert_eq!(
            db.query_row("SELECT value FROM sentinel", [], |r| r.get::<_, String>(0))
                .unwrap(),
            "keep"
        );
        let path = state.analytics_path.clone();
        drop(state);
        drop(db);
        std::fs::remove_file(path).unwrap();
    }
    #[test]
    fn analytics_initialization_preserves_unrelated_data_and_upgrades_legacy_columns() {
        let mut state = state();
        state.analytics_path = state.cache_path.clone();
        let db = Connection::open(&state.analytics_path).unwrap();
        db.execute_batch("CREATE TABLE sentinel(value TEXT); INSERT INTO sentinel VALUES('keep'); CREATE TABLE request_events(id INTEGER PRIMARY KEY,occurred_at INTEGER,host TEXT,operation TEXT,aid INTEGER,nickname TEXT,mode TEXT,cycle_id TEXT,outcome TEXT,status INTEGER,source TEXT,cache TEXT,latency_ms INTEGER); INSERT INTO request_events(occurred_at,operation,outcome,status,latency_ms)VALUES(1,'old','success',200,0);").unwrap();
        state.event(&serde_json::json!({"at":2,"operation":"player_search","outcome":"not_found","status":200,"source":"index","total_ms":1})).unwrap();
        assert_eq!(
            db.query_row("SELECT value FROM sentinel", [], |r| r.get::<_, String>(0))
                .unwrap(),
            "keep"
        );
        assert_eq!(
            db.query_row("SELECT COUNT(*) FROM request_events", [], |r| r
                .get::<_, i64>(0))
                .unwrap(),
            2
        );
        assert!(
            db.prepare("SELECT failure_stage,request_id,worker_ms FROM request_events")
                .is_ok()
        );
        let path = state.analytics_path.clone();
        drop(state);
        drop(db);
        std::fs::remove_file(path).unwrap();
    }
    #[test]
    fn analytics_does_not_switch_wal_and_can_retry_after_mode_is_restored() {
        let mut state = state();
        state.analytics_path = state.cache_path.clone();
        let db = Connection::open(&state.analytics_path).unwrap();
        db.execute_batch("PRAGMA journal_mode=WAL; CREATE TABLE sentinel(value TEXT); INSERT INTO sentinel VALUES('keep')").unwrap();
        let event = serde_json::json!({"at":1,"operation":"player_search","outcome":"success","status":200,"total_ms":1});
        assert!(state.event(&event).is_err());
        assert_eq!(
            db.pragma_query_value(None, "journal_mode", |r| r.get::<_, String>(0))
                .unwrap(),
            "wal"
        );
        assert_eq!(
            db.query_row("SELECT value FROM sentinel", [], |r| r.get::<_, String>(0))
                .unwrap(),
            "keep"
        );
        db.execute_batch("PRAGMA journal_mode=DELETE").unwrap();
        state.event(&event).unwrap();
        let path = state.analytics_path.clone();
        drop(state);
        drop(db);
        std::fs::remove_file(path).unwrap();
    }
    #[test]
    fn analytics_bad_legacy_schema_fails_without_changing_unrelated_data() {
        let mut state = state();
        state.analytics_path = state.cache_path.clone();
        let db = Connection::open(&state.analytics_path).unwrap();
        db.execute_batch("CREATE TABLE sentinel(value TEXT); INSERT INTO sentinel VALUES('keep'); CREATE TABLE request_events(broken TEXT)").unwrap();
        assert!(state.event(&serde_json::json!({"at":1,"operation":"player_search","outcome":"success","status":200,"total_ms":1})).is_err());
        assert_eq!(
            db.query_row("SELECT value FROM sentinel", [], |r| r.get::<_, String>(0))
                .unwrap(),
            "keep"
        );
        assert_eq!(
            db.query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE name='idx_request_events_time'",
                [],
                |r| r.get::<_, i64>(0)
            )
            .unwrap(),
            0
        );
        let path = state.analytics_path.clone();
        drop(state);
        drop(db);
        std::fs::remove_file(path).unwrap();
    }
}

#[cfg(test)]
mod arena_tests {
    use super::*;
    #[test]
    fn failed_version_read_retries_and_sees_external_revision_updates() {
        let path = env::temp_dir().join(format!(
            "arena-version-{}-{}.db",
            std::process::id(),
            crate::now_ms()
        ));
        let mut state = State::from_env();
        state.players_path = path.to_string_lossy().into();
        assert_eq!(state.arena_version(), 0);
        assert!(!path.exists());
        let db = Connection::open(&path).unwrap();
        assert_eq!(state.arena_version(), 0);
        db.execute_batch("CREATE TABLE arena_profile_sync_meta(key TEXT PRIMARY KEY,value TEXT);INSERT INTO arena_profile_sync_meta VALUES('dynamic_cache_version','0x10')").unwrap();
        assert_eq!(state.arena_version(), 16);
        db.execute("UPDATE arena_profile_sync_meta SET value='17'", [])
            .unwrap();
        assert_eq!(state.arena_version(), 17);
        db.execute(
            "UPDATE arena_profile_sync_meta SET value='9007199254740992'",
            [],
        )
        .unwrap();
        assert_eq!(state.arena_version(), 0);
        drop(state);
        drop(db);
        let _ = std::fs::remove_file(path);
    }
    #[test]
    fn publication_staleness_is_strictly_after_six_and_a_half_hours() {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch("CREATE TABLE average_publication_current(scope TEXT,generation INTEGER);CREATE TABLE average_publication_payloads(scope TEXT,generation INTEGER,variant TEXT,generated_at INTEGER,payload_json TEXT);CREATE TABLE average_publication_state(scope TEXT,last_error);INSERT INTO average_publication_current VALUES('arena',2);INSERT INTO average_publication_payloads VALUES('arena',2,'standard:teamFight:median',10,'{}');").unwrap();
        let mut state = State::from_env();
        state.reader = Some(db);
        assert!(
            !state
                .publication("standard:teamFight:median", 23_400_010)
                .unwrap()
                .stale
        );
        assert!(
            state
                .publication("standard:teamFight:median", 23_400_011)
                .unwrap()
                .stale
        );
        state
            .reader
            .as_mut()
            .unwrap()
            .execute(
                "INSERT INTO average_publication_state VALUES('arena','error')",
                [],
            )
            .unwrap();
        assert!(
            state
                .publication("standard:teamFight:median", 11)
                .unwrap()
                .stale
        );
        assert!(state.publication("missing", 11).is_none());
        let db = state.reader.as_mut().unwrap();
        db.execute(
            "UPDATE average_publication_payloads SET generated_at=9007199254740993",
            [],
        )
        .unwrap();
        assert!(state.publication("standard:teamFight:median", 11).is_none());
        state
            .reader
            .as_mut()
            .unwrap()
            .execute(
                "UPDATE average_publication_payloads SET generated_at=10",
                [],
            )
            .unwrap();
        state
            .reader
            .as_mut()
            .unwrap()
            .execute(
                "UPDATE average_publication_state SET last_error=9007199254740993",
                [],
            )
            .unwrap();
        assert!(state.publication("standard:teamFight:median", 11).is_none());
        state
            .reader
            .as_mut()
            .unwrap()
            .execute(
                "UPDATE average_publication_state SET last_error='9007199254740993'",
                [],
            )
            .unwrap();
        assert!(state.publication("standard:teamFight:median", 11).is_some());
        state.reader.as_mut().unwrap().execute_batch("UPDATE average_publication_current SET generation=9007199254740993;UPDATE average_publication_payloads SET generation=9007199254740993").unwrap();
        assert!(state.publication("standard:teamFight:median", 11).is_none());
    }
}
