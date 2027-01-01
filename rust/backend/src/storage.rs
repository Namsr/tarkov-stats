use rusqlite::{Connection, OpenFlags, OptionalExtension, params};
use serde_json::Value;
use std::{env, sync::Arc, thread};
use tokio::sync::{Mutex, mpsc, oneshot};

const SCHEMA: &str = "CREATE TABLE IF NOT EXISTS statistics_response_cache(cache_key TEXT PRIMARY KEY,payload_json TEXT NOT NULL,generated_at INTEGER NOT NULL,payload_bytes INTEGER NOT NULL)";
enum Command {
    Read(String, oneshot::Sender<Option<Value>>),
    Write(String, Value, i64, oneshot::Sender<()>),
    SealCacheWrites(
        u64,
        oneshot::Sender<Result<CacheWriteReceipt, CacheWriteSealError>>,
    ),
    Event(Value),
    ArenaVersion(oneshot::Sender<u64>),
    AchievementBaseline(String, i64, oneshot::Sender<Option<AchievementRead>>),
    SeasonalAchievementBaseline(String, i64, oneshot::Sender<Option<AchievementRead>>),
    SeasonalReference(
        String,
        Option<i64>,
        oneshot::Sender<Option<crate::reference::scoped::Read>>,
    ),
    ReadReference(crate::reference::Mode, oneshot::Sender<Option<Value>>),
    WriteReference(crate::reference::Mode, Value, oneshot::Sender<()>),
    Publication(
        PublicationScope,
        String,
        i64,
        oneshot::Sender<Option<Publication>>,
    ),
    ActiveOwnership(
        String,
        i64,
        oneshot::Sender<Option<crate::progression::ownership::Read>>,
    ),
    Progression(
        String,
        String,
        i64,
        oneshot::Sender<Option<crate::progression::Published>>,
    ),
}
#[derive(Clone, Debug)]
pub enum PublicationScope {
    Regular,
    Pve,
    Arena,
    Seasonal(String),
}
impl PublicationScope {
    fn as_str(&self) -> &str {
        match self {
            Self::Regular => "regular",
            Self::Pve => "pve",
            Self::Arena => "arena",
            Self::Seasonal(scope) => scope,
        }
    }
}
pub struct AchievementRead {
    pub value: Option<Value>,
    pub store_open_ms: u64,
    pub error: bool,
}
#[derive(Clone, Debug)]
pub struct Publication {
    pub generation: f64,
    pub generated_at: f64,
    pub stale: bool,
    pub payload: Value,
}
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct CacheWriteReceipt {
    pub(crate) accepted: u64,
}
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum CacheWriteSealError {
    ActorUnavailable,
    Incomplete {
        accepted: u64,
        finished: u64,
        failed: u64,
        writer_closed: bool,
    },
}
#[derive(Default)]
struct CacheAdmission {
    sealed: bool,
    accepted: u64,
}
#[derive(Clone)]
pub struct Storage {
    sender: mpsc::Sender<Command>,
    cache_admission: Arc<Mutex<CacheAdmission>>,
}
struct State {
    cache_path: String,
    players_path: String,
    players: Option<Connection>,
    analytics_path: String,
    reference_dir: String,
    enabled: bool,
    reader: Option<Connection>,
    writer: Option<Connection>,
    analytics: Option<Connection>,
}
// The Rust writer owns only request events in this single database. Accept the
// existing durable DELETE or WAL journal without changing it. The attached-
// database moderation transaction has its own, stricter journal-mode guard.
fn initialize_analytics(db: &Connection) -> rusqlite::Result<()> {
    let journal: String = db.pragma_query_value(None, "journal_mode", |row| row.get(0))?;
    if !journal.eq_ignore_ascii_case("delete") && !journal.eq_ignore_ascii_case("wal") {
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
            reference_dir: env::var("ACHIEVEMENTS_CACHE_DIR")
                .ok()
                .filter(|value| !value.is_empty())
                .unwrap_or_else(|| "/data".into()),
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
    fn close_cache_writer(&mut self) -> bool {
        let Some(writer) = self.writer.take() else {
            return true;
        };
        match writer.close() {
            Ok(()) => true,
            Err((writer, _)) => {
                self.writer = Some(writer);
                false
            }
        }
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
        let source_gen = key
            .starts_with("statistics-v1:achievement-baseline:seasonal:")
            .then(|| value.get("ownershipGeneration").and_then(Value::as_i64))
            .flatten();
        db.prepare_cached("INSERT INTO statistics_response_cache(cache_key,payload_json,generated_at,payload_bytes)
          VALUES(?1,?2,?3,?4) ON CONFLICT(cache_key) DO UPDATE SET payload_json=excluded.payload_json,
            generated_at=excluded.generated_at,payload_bytes=excluded.payload_bytes
          WHERE CASE WHEN ?5 IS NULL THEN excluded.generated_at>=statistics_response_cache.generated_at
                     WHEN json_valid(statistics_response_cache.payload_json) THEN
                       ?5>=COALESCE(json_extract(statistics_response_cache.payload_json,'$.ownershipGeneration'),0)
                     ELSE 1 END")?
          .execute(params![key,text,generated_at,text.len() as i64,source_gen])?;
        db.execute("DELETE FROM statistics_response_cache WHERE cache_key IN(SELECT cache_key FROM(SELECT cache_key,ROW_NUMBER()OVER(ORDER BY generated_at DESC,cache_key)AS position,SUM(payload_bytes)OVER(ORDER BY generated_at DESC,cache_key)AS bytes FROM statistics_response_cache)WHERE position>4096 OR bytes>67108864)",[])?;
        Ok(())
    }
    fn primary(&mut self) -> rusqlite::Result<&mut Connection> {
        if self.players.is_none() {
            let db = Connection::open_with_flags(
                &self.players_path,
                OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
            )?;
            db.busy_timeout(std::time::Duration::from_millis(100))?;
            self.players = Some(db);
        }
        Ok(self.players.as_mut().unwrap())
    }
    fn achievement_baseline(&mut self, mode: &str, now: i64) -> AchievementRead {
        let started = std::time::Instant::now();
        let opened = self.primary();
        let store_open_ms = started.elapsed().as_millis() as u64;
        let (value, error) = (|| {
            if !["regular", "pve"].contains(&mode) {
                return (None, false);
            }
            let Ok(db) = opened else {
                return (None, false);
            };
            let exists=db.prepare_cached("SELECT 1 FROM sqlite_master WHERE type='table' AND name='achievement_baseline_publications'").ok().and_then(|mut statement|statement.query_row([],|_|Ok(())).optional().ok().flatten()).is_some();
            if !exists {
                return (None, false);
            }
            let row=db.prepare_cached("SELECT mode,generation,generated_at,total,achievements_json FROM achievement_baseline_publications WHERE mode=? AND length(CAST(achievements_json AS BLOB))<=1048576").and_then(|mut statement|statement.query_row([mode],|row|{
                for index in 0..5{if let rusqlite::types::ValueRef::Integer(value)=row.get_ref(index)? && !(-9007199254740991..=9007199254740991).contains(&value){return Err(rusqlite::Error::IntegralValueOutOfRange(index,value));}}
                let string=|value:rusqlite::types::ValueRef<'_>|match value{rusqlite::types::ValueRef::Text(bytes)=>Some(String::from_utf8_lossy(bytes).into_owned()),_=>None};
                Ok((string(row.get_ref(0)?),sql_number(row.get_ref(1)?),sql_number(row.get_ref(2)?),sql_number(row.get_ref(3)?),string(row.get_ref(4)?)))
            }).optional());
            let row = match row {
                Ok(Some(row)) => row,
                Ok(None) => return (None, false),
                Err(_) => return (None, true),
            };
            let (Some(selected), Some(generation), Some(generated_at), Some(total), Some(payload)) =
                row
            else {
                return (None, false);
            };
            let Ok(entries) = serde_json::from_str::<Value>(&payload) else {
                return (None, false);
            };
            (
                crate::achievements::parse_published(
                    &serde_json::json!({"mode":selected,"generation":generation,"generated_at":generated_at,"total":total,"achievements":entries}),
                    now,
                ),
                false,
            )
        })();
        AchievementRead {
            value,
            store_open_ms,
            error,
        }
    }
    fn reference_path(&self, mode: crate::reference::Mode) -> std::path::PathBuf {
        let directory = self.reference_dir.trim_end_matches(['/', '\\']);
        std::path::PathBuf::from(format!("{directory}/achievements-{}.json", mode.as_str()))
    }
    fn read_reference(&self, mode: crate::reference::Mode) -> Option<Value> {
        use std::io::Read;
        let file = std::fs::File::open(self.reference_path(mode)).ok()?;
        if file.metadata().ok()?.len() > crate::reference::FILE_LIMIT as u64 {
            return None;
        }
        let mut bytes = Vec::new();
        file.take(crate::reference::FILE_LIMIT as u64 + 1)
            .read_to_end(&mut bytes)
            .ok()?;
        if bytes.len() > crate::reference::FILE_LIMIT {
            return None;
        }
        serde_json::from_slice(&bytes).ok()
    }
    fn write_reference(&self, mode: crate::reference::Mode, value: &Value) -> std::io::Result<()> {
        use std::io::Write;
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let bytes = serde_json::to_vec(value)?;
        if bytes.len() > crate::reference::FILE_LIMIT {
            return Ok(());
        }
        let path = self.reference_path(mode);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let temporary = path.with_file_name(format!(
            "achievements-{}.json.{}.{}.{}.tmp",
            mode.as_str(),
            std::process::id(),
            crate::now_ms(),
            NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        let result = (|| {
            let mut options = std::fs::OpenOptions::new();
            options.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                options.mode(0o600);
            }
            let mut file = options.open(&temporary)?;
            file.write_all(&bytes)?;
            drop(file);
            std::fs::rename(&temporary, &path)
        })();
        if result.is_err() {
            let _ = std::fs::remove_file(&temporary);
        }
        result
    }
    fn arena_version(&mut self) -> u64 {
        if self.primary().is_err() {
            return 0;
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
    fn publication(
        &mut self,
        scope: PublicationScope,
        variant: &str,
        now: i64,
    ) -> Option<Publication> {
        let db = self.cache(false).ok()?;
        let row=db.prepare_cached("SELECT p.generation,p.generated_at,p.payload_json,s.last_error FROM average_publication_current c JOIN average_publication_payloads p ON p.scope=c.scope AND p.generation=c.generation LEFT JOIN average_publication_state s ON s.scope=c.scope WHERE c.scope=? AND p.variant=? AND length(CAST(p.payload_json AS BLOB))<=1048576").ok()?.query_row([scope.as_str(),variant],|row|{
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
            db.prepare_cached("INSERT INTO request_events(occurred_at,host,operation,aid,mode,cycle_id,outcome,status,source,cache,storage,failure_stage,error_code,latency_ms,cohort_ms,queue_ms,worker_ms,request_id,averages_ms,store_open_ms,baseline_ms,metadata_ms,mastery_ms,store_read_ms,profile_ms,risk_ms)VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)")?.execute(params![number("at"),text("host"),operation,number("aid"),mode,text("cycle"),text("outcome"),number("status"),text("source"),text("cache"),text("storage"),text("failure_stage"),text("error_code"),number("total_ms"),number("cohort_ms"),number("queue_ms"),number("worker_ms"),text("request_id"),number("averages_ms"),number("store_open_ms"),number("baseline_ms"),number("metadata_ms"),number("mastery_ms"),number("store_read_ms"),number("profile_ms"),number("risk_ms")])?;
        }
        Ok(())
    }
}
impl Storage {
    pub fn start() -> Self {
        Self::start_inner(128, State::from_env)
    }
    fn start_inner(capacity: usize, initialize: impl FnOnce() -> State + Send + 'static) -> Self {
        let (sender, mut receiver) = mpsc::channel(capacity);
        thread::Builder::new()
            .name("rust-api-storage".into())
            .spawn(move || {
                let mut state = initialize();
                let mut active_ownership = crate::progression::ownership::Latest::default();
                let mut retry_analytics = std::time::Instant::now();
                let mut finished = 0_u64;
                let mut failed = 0_u64;
                while let Some(command) = receiver.blocking_recv() {
                    match command {
                        Command::Read(key, reply) => {
                            let _ = reply.send(state.read(&key));
                        }
                        Command::Write(key, value, at, reply) => {
                            if state.write(&key, &value, at).is_err() {
                                failed += 1;
                                eprintln!("Rust statistics cache write unavailable");
                            }
                            finished += 1;
                            let _ = reply.send(());
                        }
                        Command::SealCacheWrites(accepted, reply) => {
                            let writer_closed = state.close_cache_writer();
                            let result = if writer_closed && finished == accepted && failed == 0 {
                                Ok(CacheWriteReceipt { accepted })
                            } else {
                                Err(CacheWriteSealError::Incomplete {
                                    accepted,
                                    finished,
                                    failed,
                                    writer_closed,
                                })
                            };
                            let _ = reply.send(result);
                        }
                        Command::ArenaVersion(reply) => {
                            let _ = reply.send(state.arena_version());
                        }
                        Command::AchievementBaseline(mode, now, reply) => {
                            let _ = reply.send(Some(state.achievement_baseline(&mode, now)));
                        }
                        Command::SeasonalAchievementBaseline(cycle, now, reply) => {
                            let _ = reply.send(Some(AchievementRead {
                                value: crate::progression::read_achievement_baseline(&cycle, now),
                                store_open_ms: 0,
                                error: false,
                            }));
                        }
                        Command::SeasonalReference(cycle, known, reply) => {
                            let loaded = if cycle == crate::reference::scoped::ACTIVE {
                                crate::progression::open()
                                    .and_then(|db| crate::reference::scoped::changed(&db, known))
                            } else {
                                state
                                    .read_reference(crate::reference::Mode::Seasonal)
                                    .and_then(|root| {
                                        crate::reference::scoped::legacy(&root, &cycle)
                                    })
                                    .map(|entries| {
                                        crate::reference::scoped::Read::Published(entries, 0)
                                    })
                            };
                            let _ = reply.send(loaded);
                        }
                        Command::ReadReference(mode, reply) => {
                            let _ = reply.send(state.read_reference(mode));
                        }
                        Command::WriteReference(mode, value, reply) => {
                            if state.write_reference(mode, &value).is_err() {
                                eprintln!("Tarkov achievement file cache write unavailable");
                            }
                            let _ = reply.send(());
                        }
                        Command::Publication(scope, variant, now, reply) => {
                            let _ = reply.send(state.publication(scope, &variant, now));
                        }
                        Command::ActiveOwnership(cycle, now, reply) => {
                            let _ = reply.send(active_ownership.read(&cycle, now));
                        }
                        Command::Progression(mode, cycle, now, reply) => {
                            let _ = reply.send(crate::progression::read(&mode, &cycle, now));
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
        Self {
            sender,
            cache_admission: Arc::new(Mutex::new(CacheAdmission::default())),
        }
    }
    pub async fn read(&self, key: String) -> Option<Value> {
        let (reply, answer) = oneshot::channel();
        self.sender.try_send(Command::Read(key, reply)).ok()?;
        answer.await.ok().flatten()
    }
    pub async fn write(&self, key: String, value: Value, at: i64) {
        let (reply, answer) = oneshot::channel();
        let queued = {
            let mut gate = self.cache_admission.lock().await;
            if let Some(accepted) = gate.accepted.checked_add(1)
                && !gate.sealed
                && self
                    .sender
                    .try_send(Command::Write(key, value, at, reply))
                    .is_ok()
            {
                gate.accepted = accepted;
                true
            } else {
                false
            }
        };
        if queued {
            let _ = answer.await;
        }
    }
    /// Permanently stop admitting cache writes for this actor. Only an Ok receipt
    /// certifies that all admitted attempts settled without error and the actor's
    /// cache writer connection closed. Intentional cache no-ops count as settled.
    /// Errors are cumulative since actor start; other writers to the DB are out of scope.
    /// Cancellation after closing the gate does not reopen it. A new caller can
    /// await another receipt for the same cut; it does not retry the writes.
    pub(crate) async fn seal_cache_writes(&self) -> Result<CacheWriteReceipt, CacheWriteSealError> {
        let accepted = {
            let mut gate = self.cache_admission.lock().await;
            gate.sealed = true;
            gate.accepted
        };
        // No Write can enter after the cut. Backpressure on the shared FIFO
        // delays this command, rather than silently dropping the barrier.
        let (reply, answer) = oneshot::channel();
        self.sender
            .send(Command::SealCacheWrites(accepted, reply))
            .await
            .map_err(|_| CacheWriteSealError::ActorUnavailable)?;
        answer
            .await
            .map_err(|_| CacheWriteSealError::ActorUnavailable)?
    }
    pub async fn arena_version(&self) -> u64 {
        let (reply, answer) = oneshot::channel();
        if self.sender.try_send(Command::ArenaVersion(reply)).is_err() {
            return 0;
        }
        answer.await.unwrap_or(0)
    }
    pub async fn publication(&self, variant: String, now: i64) -> Option<Publication> {
        self.scoped_publication(PublicationScope::Arena, variant, now)
            .await
    }
    pub async fn scoped_publication(
        &self,
        scope: PublicationScope,
        variant: String,
        now: i64,
    ) -> Option<Publication> {
        let (reply, answer) = oneshot::channel();
        self.sender
            .try_send(Command::Publication(scope, variant, now, reply))
            .ok()?;
        answer.await.ok().flatten()
    }
    pub(crate) async fn active_ownership(
        &self,
        cycle: String,
        now: i64,
    ) -> Option<crate::progression::ownership::Read> {
        let (reply, answer) = oneshot::channel();
        self.sender
            .try_send(Command::ActiveOwnership(cycle, now, reply))
            .ok()?;
        answer.await.ok().flatten()
    }
    pub async fn progression(
        &self,
        mode: String,
        cycle: String,
        now: i64,
    ) -> Option<crate::progression::Published> {
        let (reply, answer) = oneshot::channel();
        self.sender
            .try_send(Command::Progression(mode, cycle, now, reply))
            .ok()?;
        answer.await.ok().flatten()
    }
    pub async fn achievement_baseline(&self, mode: String, now: i64) -> Option<AchievementRead> {
        let (reply, answer) = oneshot::channel();
        self.sender
            .try_send(Command::AchievementBaseline(mode, now, reply))
            .ok()?;
        answer.await.ok().flatten()
    }
    pub async fn seasonal_achievement_baseline(
        &self,
        cycle: String,
        now: i64,
    ) -> Option<AchievementRead> {
        let (reply, answer) = oneshot::channel();
        self.sender
            .try_send(Command::SeasonalAchievementBaseline(cycle, now, reply))
            .ok()?;
        answer.await.ok().flatten()
    }
    pub(crate) async fn seasonal_reference(
        &self,
        cycle: &str,
        known: Option<i64>,
    ) -> Option<crate::reference::scoped::Read> {
        let (reply, answer) = oneshot::channel();
        self.sender
            .try_send(Command::SeasonalReference(cycle.into(), known, reply))
            .ok()?;
        answer.await.ok().flatten()
    }
    pub async fn read_reference(&self, mode: crate::reference::Mode) -> Option<Value> {
        let (reply, answer) = oneshot::channel();
        self.sender
            .try_send(Command::ReadReference(mode, reply))
            .ok()?;
        answer.await.ok().flatten()
    }
    pub async fn write_reference(&self, mode: crate::reference::Mode, value: Value) {
        let (reply, answer) = oneshot::channel();
        if self
            .sender
            .try_send(Command::WriteReference(mode, value, reply))
            .is_ok()
        {
            let _ = answer.await;
        }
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
    pub(super) fn state() -> State {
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
            reference_dir: path.with_extension("reference").to_string_lossy().into(),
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
        db.execute_batch("CREATE TABLE request_events(occurred_at INTEGER NOT NULL,host TEXT,operation TEXT,aid INTEGER,mode TEXT,cycle_id TEXT,outcome TEXT,status INTEGER,source TEXT,cache TEXT,storage TEXT,failure_stage TEXT,error_code TEXT,latency_ms INTEGER,cohort_ms INTEGER,queue_ms INTEGER,worker_ms INTEGER,request_id TEXT,averages_ms INTEGER,store_open_ms INTEGER,baseline_ms INTEGER,metadata_ms INTEGER)").unwrap();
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
        state.event(&serde_json::json!({"at":300,"operation":"player_profile","mode":"regular","outcome":"success","status":200,"total_ms":42,"store_read_ms":34,"queue_ms":30,"worker_ms":4,"risk_ms":0,"mastery_ms":2})).unwrap();
        let row: [Option<i64>; 8] = db.query_row(
            "SELECT store_read_ms,queue_ms,worker_ms,risk_ms,mastery_ms,profile_ms,baseline_ms,metadata_ms FROM request_events WHERE occurred_at=300",
            [], |r| Ok([r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?,r.get(5)?,r.get(6)?,r.get(7)?]),
        ).unwrap();
        assert_eq!(
            row,
            [
                Some(34),
                Some(30),
                Some(4),
                Some(0),
                Some(2),
                None,
                None,
                None
            ]
        );
        let path = state.analytics_path.clone();
        drop(state);
        drop(db);
        let _ = std::fs::remove_file(path);
    }
    #[test]
    fn achievement_reader_preserves_decode_errors_and_invalid_publication_distinction() {
        let mut state = state();
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch("CREATE TABLE achievement_baseline_publications(mode TEXT,generation,generated_at,total,achievements_json TEXT);INSERT INTO achievement_baseline_publications VALUES('pve',1,1,10,'[{\"ach_id\":\"id\",\"owners\":2,\"meanHours\":100,\"stdHours\":0,\"earlyHours\":0}]')").unwrap();
        state.players = Some(db);
        let read = state.achievement_baseline("pve", 100);
        assert!(!read.error);
        assert_eq!(read.value.unwrap()["rows"][0]["unlockHours"], 0.0);
        state
            .players
            .as_mut()
            .unwrap()
            .execute(
                "UPDATE achievement_baseline_publications SET generation=9007199254740993",
                [],
            )
            .unwrap();
        assert!(state.achievement_baseline("pve", 100).error);
        state.players.as_mut().unwrap().execute("UPDATE achievement_baseline_publications SET generation=1,achievements_json='broken'",[]).unwrap();
        let read = state.achievement_baseline("pve", 100);
        assert!(!read.error);
        assert!(read.value.is_none());
    }
    #[test]
    fn reference_files_replace_atomically_and_oversized_values_do_not_create_directories() {
        let mut state = state();
        let directory = state.reference_dir.clone();
        let mode = crate::reference::Mode::Regular;
        state
            .write_reference(mode, &serde_json::json!({"version":2,"savedAt":1}))
            .unwrap();
        assert_eq!(state.read_reference(mode).unwrap()["savedAt"], 1);
        state
            .write_reference(mode, &serde_json::json!({"version":2,"savedAt":2}))
            .unwrap();
        assert_eq!(state.read_reference(mode).unwrap()["savedAt"], 2);
        let path = state.reference_path(mode);
        assert_eq!(std::fs::read_dir(&directory).unwrap().count(), 1);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
        std::fs::remove_file(path).unwrap();
        std::fs::remove_dir(&directory).unwrap();
        state.reference_dir = format!("{directory}-large");
        state
            .write_reference(
                mode,
                &Value::String("x".repeat(crate::reference::FILE_LIMIT)),
            )
            .unwrap();
        assert!(!std::path::Path::new(&state.reference_dir).exists());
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
    fn analytics_writes_to_existing_wal_without_switch_or_archive_loss() {
        let mut state = state();
        state.analytics_path = state.cache_path.clone();
        let db = Connection::open(&state.analytics_path).unwrap();
        db.execute_batch("PRAGMA journal_mode=WAL;
            CREATE TABLE sentinel(value TEXT); INSERT INTO sentinel VALUES('keep');
            CREATE TABLE analytics_monthly(month TEXT, events INTEGER);
            INSERT INTO analytics_monthly VALUES('2026-09',42);
            CREATE TABLE request_events(id INTEGER PRIMARY KEY,occurred_at INTEGER,host TEXT,operation TEXT,aid INTEGER,nickname TEXT,mode TEXT,cycle_id TEXT,outcome TEXT,status INTEGER,source TEXT,cache TEXT,latency_ms INTEGER);
            INSERT INTO request_events(occurred_at,operation,outcome,status,latency_ms)VALUES(1,'old','success',200,0);").unwrap();
        let event = serde_json::json!({"at":2,"operation":"player_search","host":"tarkovstats.ru","aid":42,"nickname":"Exact","outcome":"success","status":200,"source":"index","total_ms":1});
        state.event(&event).unwrap();
        assert_eq!(
            db.query_row("SELECT COUNT(*) FROM request_events", [], |r| r
                .get::<_, i64>(0))
                .unwrap(),
            2
        );
        // A live read transaction observes a stable snapshot as a WAL writer
        // commits another event. No forced checkpoint or journal-mode change.
        db.execute_batch("BEGIN").unwrap();
        assert_eq!(
            db.query_row("SELECT COUNT(*) FROM request_events", [], |r| r
                .get::<_, i64>(0))
                .unwrap(),
            2
        );
        let next = serde_json::json!({"at":3,"operation":"player_search","outcome":"not_found","status":200,"total_ms":1});
        state.event(&next).unwrap();
        assert_eq!(
            db.query_row("SELECT COUNT(*) FROM request_events", [], |r| r
                .get::<_, i64>(0))
                .unwrap(),
            2
        );
        db.execute_batch("COMMIT").unwrap();
        // Another writer still owns its transaction until it releases the lock.
        db.execute_batch("BEGIN IMMEDIATE").unwrap();
        let later = serde_json::json!({"at":4,"operation":"average","outcome":"success","status":200,"total_ms":2});
        assert!(state.event(&later).is_err());
        db.execute_batch("ROLLBACK").unwrap();
        state.event(&later).unwrap();
        assert_eq!(
            db.query_row("SELECT COUNT(*) FROM request_events", [], |r| r
                .get::<_, i64>(0))
                .unwrap(),
            4
        );
        assert_eq!(
            db.query_row(
                "SELECT COUNT(*) FROM request_events WHERE occurred_at=4",
                [],
                |r| r.get::<_, i64>(0)
            )
            .unwrap(),
            1
        );
        assert_eq!(
            db.query_row(
                "SELECT nickname FROM request_events WHERE occurred_at=2",
                [],
                |r| r.get::<_, String>(0)
            )
            .unwrap(),
            "Exact"
        );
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
        assert_eq!(
            db.query_row("SELECT events FROM analytics_monthly", [], |r| r
                .get::<_, i64>(0))
                .unwrap(),
            42
        );
        assert_eq!(
            db.pragma_query_value(None, "quick_check", |r| r.get::<_, String>(0))
                .unwrap(),
            "ok"
        );
        let path = state.analytics_path.clone();
        drop(state);
        drop(db);
        std::fs::remove_file(path).unwrap();
    }
    #[test]
    fn analytics_rejects_non_durable_journal_without_schema_writes() {
        let db = Connection::open_in_memory().unwrap();
        assert!(initialize_analytics(&db).is_err());
        assert_eq!(
            db.query_row(
                "SELECT COUNT(*) FROM sqlite_schema WHERE name='request_events'",
                [],
                |r| r.get::<_, i64>(0)
            )
            .unwrap(),
            0
        );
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
                .publication(
                    PublicationScope::Arena,
                    "standard:teamFight:median",
                    23_400_010
                )
                .unwrap()
                .stale
        );
        assert!(
            state
                .publication(
                    PublicationScope::Arena,
                    "standard:teamFight:median",
                    23_400_011
                )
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
                .publication(PublicationScope::Arena, "standard:teamFight:median", 11)
                .unwrap()
                .stale
        );
        assert!(
            state
                .publication(PublicationScope::Arena, "missing", 11)
                .is_none()
        );
        let db = state.reader.as_mut().unwrap();
        db.execute(
            "UPDATE average_publication_payloads SET generated_at=9007199254740993",
            [],
        )
        .unwrap();
        assert!(
            state
                .publication(PublicationScope::Arena, "standard:teamFight:median", 11)
                .is_none()
        );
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
        assert!(
            state
                .publication(PublicationScope::Arena, "standard:teamFight:median", 11)
                .is_none()
        );
        state
            .reader
            .as_mut()
            .unwrap()
            .execute(
                "UPDATE average_publication_state SET last_error='9007199254740993'",
                [],
            )
            .unwrap();
        assert!(
            state
                .publication(PublicationScope::Arena, "standard:teamFight:median", 11)
                .is_some()
        );
        state.reader.as_mut().unwrap().execute_batch("UPDATE average_publication_current SET generation=9007199254740993;UPDATE average_publication_payloads SET generation=9007199254740993").unwrap();
        assert!(
            state
                .publication(PublicationScope::Arena, "standard:teamFight:median", 11)
                .is_none()
        );
    }
    #[test]
    fn publication_scopes_do_not_mix_equal_generations_and_variants() {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch("CREATE TABLE average_publication_current(scope TEXT,generation INTEGER);CREATE TABLE average_publication_payloads(scope TEXT,generation INTEGER,variant TEXT,generated_at INTEGER,payload_json TEXT);CREATE TABLE average_publication_state(scope TEXT,last_error);").unwrap();
        for (scope, count) in [("regular", 10), ("pve", 20), ("arena", 30)] {
            db.execute(
                "INSERT INTO average_publication_current VALUES(?,1)",
                [scope],
            )
            .unwrap();
            db.execute(
                "INSERT INTO average_publication_payloads VALUES(?,1,'standard:median:all',10,?)",
                params![scope, format!("{{\"count\":{count}}}")],
            )
            .unwrap();
        }
        let mut state = State::from_env();
        state.reader = Some(db);
        for (scope, count) in [
            (PublicationScope::Regular, 10),
            (PublicationScope::Pve, 20),
            (PublicationScope::Arena, 30),
        ] {
            let value = state.publication(scope, "standard:median:all", 11).unwrap();
            assert_eq!(value.payload["count"], count);
        }
    }
}

#[cfg(test)]
mod cache_write_seal_tests {
    use super::{tests::state, *};
    use serde_json::json;
    use std::{
        future::{Future, poll_fn},
        pin::Pin,
        task::Poll,
        time::Duration,
    };

    const LIMIT: Duration = Duration::from_secs(5);

    async fn bounded<F: Future>(future: F) -> F::Output {
        tokio::time::timeout(LIMIT, future)
            .await
            .expect("fixture must finish")
    }

    async fn pending(mut future: Pin<&mut impl Future>) {
        poll_fn(|cx| {
            assert!(future.as_mut().poll(cx).is_pending());
            Poll::Ready(())
        })
        .await
    }

    #[tokio::test]
    async fn cache_seal_waits_behind_full_queue_and_other_commands_continue() {
        let mut fixture = state();
        let db_path = fixture.cache_path.clone();
        let analytics_path = std::path::Path::new(&db_path).with_extension("analytics.db");
        fixture.analytics_path = analytics_path.to_string_lossy().into();
        let (unblock, wait) = std::sync::mpsc::channel();
        let storage = Storage::start_inner(2, move || {
            wait.recv_timeout(LIMIT).unwrap();
            fixture
        });
        let mut one = std::pin::pin!(storage.write("one".into(), json!(1), 1));
        let mut two = std::pin::pin!(storage.write("two".into(), json!(2), 2));
        pending(one.as_mut()).await;
        pending(two.as_mut()).await;
        bounded(storage.write("full".into(), json!(3), 3)).await;
        let mut seal = std::pin::pin!(storage.seal_cache_writes());
        pending(seal.as_mut()).await;
        unblock.send(()).unwrap();
        bounded(one).await;
        bounded(two).await;
        assert_eq!(bounded(seal).await, Ok(CacheWriteReceipt { accepted: 2 }));
        // There were no other connections. Closing the last writable handle
        // must finish SQLite's WAL cleanup before the actor acknowledges.
        assert!(std::path::Path::new(&db_path).is_file());
        assert!(!std::path::Path::new(&format!("{db_path}-wal")).exists());
        bounded(storage.write("late".into(), json!(4), 4)).await;
        assert_eq!(bounded(storage.read("one".into())).await, Some(json!(1)));
        assert_eq!(bounded(storage.read("two".into())).await, Some(json!(2)));
        assert_eq!(bounded(storage.read("full".into())).await, None);
        assert_eq!(bounded(storage.read("late".into())).await, None);
        let mode = crate::reference::Mode::Regular;
        bounded(storage.write_reference(mode, json!({"fixture":1}))).await;
        assert_eq!(
            bounded(storage.read_reference(mode)).await,
            Some(json!({"fixture":1}))
        );
        storage.event(json!({"operation":"player_search","at":1,"outcome":"success","status":200,"total_ms":1}));
        // A read queued after the event witnesses that the same actor ran it.
        assert_eq!(bounded(storage.read("one".into())).await, Some(json!(1)));
        let db =
            Connection::open_with_flags(analytics_path, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
        assert_eq!(
            db.query_row::<i64, _, _>("SELECT COUNT(*) FROM request_events", [], |row| row.get(0))
                .unwrap(),
            1
        );
    }

    #[tokio::test]
    async fn dropped_seal_does_not_reopen_admission() {
        let fixture = state();
        let (unblock, wait) = std::sync::mpsc::channel();
        let storage = Storage::start_inner(1, move || {
            wait.recv_timeout(LIMIT).unwrap();
            fixture
        });
        let mut one = std::pin::pin!(storage.write("one".into(), json!(1), 1));
        pending(one.as_mut()).await;
        let mut seal = Box::pin(storage.seal_cache_writes());
        pending(seal.as_mut()).await;
        drop(seal);
        unblock.send(()).unwrap();
        bounded(one).await;
        bounded(storage.clone().write("late".into(), json!(2), 2)).await;
        assert_eq!(
            bounded(storage.seal_cache_writes()).await,
            Ok(CacheWriteReceipt { accepted: 1 })
        );
        assert_eq!(bounded(storage.read("late".into())).await, None);
    }

    #[tokio::test]
    async fn partial_sqlite_failure_cannot_be_reported_as_success() {
        let fixture = state();
        let db = Connection::open(&fixture.cache_path).unwrap();
        db.execute_batch(SCHEMA).unwrap();
        // INSERT completes. Deliberately make the subsequent eviction fail.
        db.execute_batch("INSERT INTO statistics_response_cache VALUES('sentinel','0',0,70000000);
          CREATE TRIGGER forbid_evict BEFORE DELETE ON statistics_response_cache BEGIN SELECT RAISE(ABORT,'fixture');END;").unwrap();
        drop(db);
        let storage = Storage::start_inner(2, move || fixture);
        bounded(storage.write("partial".into(), json!(1), 1)).await;
        assert_eq!(
            bounded(storage.seal_cache_writes()).await,
            Err(CacheWriteSealError::Incomplete {
                accepted: 1,
                finished: 1,
                failed: 1,
                writer_closed: true,
            })
        );
        assert_eq!(
            bounded(storage.read("partial".into())).await,
            Some(json!(1))
        );
    }

    #[tokio::test]
    async fn worker_panic_loses_receipt_in_both_channel_states() {
        for capacity in [1, 2] {
            let (crash, wait) = std::sync::mpsc::channel();
            let storage = Storage::start_inner(capacity, move || {
                wait.recv_timeout(LIMIT).unwrap();
                panic!("fixture storage panic");
            });
            let mut one = std::pin::pin!(storage.write("one".into(), json!(1), 1));
            pending(one.as_mut()).await;
            let mut seal = std::pin::pin!(storage.seal_cache_writes());
            pending(seal.as_mut()).await;
            crash.send(()).unwrap();
            assert_eq!(
                bounded(seal).await,
                Err(CacheWriteSealError::ActorUnavailable)
            );
            assert_eq!(
                bounded(storage.seal_cache_writes()).await,
                Err(CacheWriteSealError::ActorUnavailable)
            );
            bounded(one).await;
        }
    }
}
