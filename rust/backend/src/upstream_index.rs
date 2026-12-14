//! Scheduled PvE and Arena directory reads and atomic SQLite publication.
use crate::{arena, config};
use flate2::read::MultiGzDecoder;
use reqwest::{StatusCode, header};
use rusqlite::{Connection, OpenFlags, Statement, TransactionBehavior, params};
use serde::de::{Deserializer, Error as _, MapAccess, Visitor};
use serde_json::{Value, json};
use std::{
    env,
    error::Error,
    fmt,
    fs::{self, File, OpenOptions},
    io::{self, BufReader, Read, Seek, Write},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};
use url::Url;

type Result<T> = std::result::Result<T, Box<dyn Error>>;
const MAX_BYTES: usize = 128 * 1024 * 1024;
const SPOOLED_MAX_BYTES: u64 = 512 * 1024 * 1024;
const REQUEST_BUDGET: Duration = Duration::from_secs(30);

struct Index {
    mode: &'static str,
    cycle: Option<String>,
    table: String,
    next: String,
    previous: String,
    meta: String,
}
impl Index {
    fn new(mode: &'static str, cycle: Option<String>) -> Self {
        let table = if mode == "regular" {
            "player_index".to_owned()
        } else {
            format!("{mode}_player_index")
        };
        Self {
            next: format!("{table}_next"),
            previous: format!("{table}_previous"),
            meta: format!("{table}_meta"),
            mode,
            cycle,
            table,
        }
    }
    fn exists(&self, db: &Connection, table: &str) -> rusqlite::Result<bool> {
        db.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name=?1)",
            [table],
            |r| r.get(0),
        )
    }
    fn get(&self, db: &Connection, key: &str) -> Option<String> {
        if let Some(cycle) = &self.cycle {
            return db
                .query_row(
                    "SELECT value FROM seasonal_player_index_meta WHERE cycle_id=?1 AND key=?2",
                    params![cycle, key],
                    |r| r.get(0),
                )
                .ok();
        }
        db.query_row(
            &format!("SELECT value FROM {} WHERE key=?1", self.meta),
            [key],
            |r| r.get(0),
        )
        .ok()
    }
    fn set(&self, db: &Connection, key: &str, value: Option<&str>) -> rusqlite::Result<()> {
        if let Some(cycle) = &self.cycle {
            if let Some(value) = value {
                db.execute(
                    "INSERT INTO seasonal_player_index_meta(cycle_id,key,value) VALUES (?1,?2,?3)
                    ON CONFLICT(cycle_id,key) DO UPDATE SET value=excluded.value",
                    params![cycle, key, value],
                )?;
            } else {
                db.execute(
                    "DELETE FROM seasonal_player_index_meta WHERE cycle_id=?1 AND key=?2",
                    params![cycle, key],
                )?;
            }
            return Ok(());
        }
        if let Some(value) = value {
            db.execute(&format!("INSERT INTO {} (key,value) VALUES (?1,?2) ON CONFLICT(key) DO UPDATE SET value=excluded.value",self.meta),params![key,value])?;
        } else {
            db.execute(&format!("DELETE FROM {} WHERE key=?1", self.meta), [key])?;
        }
        Ok(())
    }
    fn regular(&self) -> bool {
        self.mode == "regular"
    }
    fn index_columns(&self) -> &str {
        if self.regular() {
            "nickname_lower"
        } else {
            "mode,nickname_lower,aid"
        }
    }
    fn count(&self, db: &Connection, table: &str) -> rusqlite::Result<usize> {
        if let Some(cycle) = &self.cycle {
            return db.query_row(
                &format!("SELECT COUNT(*) FROM {table} WHERE cycle_id=?1"),
                [cycle],
                |r| r.get::<_, i64>(0).map(|n| n as usize),
            );
        }
        if self.regular() {
            return db.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| {
                r.get::<_, i64>(0).map(|n| n as usize)
            });
        }
        db.query_row(
            &format!("SELECT COUNT(*) FROM {table} WHERE mode=?1"),
            [self.mode],
            |r| r.get::<_, i64>(0).map(|n| n as usize),
        )
    }
    fn create(&self, name: &str) -> String {
        if self.regular() {
            return format!("CREATE TABLE IF NOT EXISTS {name} (
                aid INTEGER PRIMARY KEY,nickname TEXT NOT NULL,nickname_lower TEXT NOT NULL,synced_at INTEGER NOT NULL);");
        }
        format!("CREATE TABLE IF NOT EXISTS {name} (
       mode TEXT NOT NULL CHECK(mode='{mode}'), aid INTEGER NOT NULL,nickname TEXT NOT NULL,nickname_lower TEXT NOT NULL,
       synced_at INTEGER NOT NULL, PRIMARY KEY(mode,aid));",mode=self.mode)
    }
}
fn validate_origin(url: &Url) -> bool {
    let local = url.scheme() == "http"
        && url
            .host_str()
            .is_some_and(|s| matches!(s, "127.0.0.1" | "[::1]"));
    (url.scheme() == "https" || local)
        && url.host_str().is_some()
        && url.username().is_empty()
        && url.password().is_none()
}
fn deadline(start: Instant) -> Result<()> {
    if start.elapsed() >= REQUEST_BUDGET {
        Err("index sync timed out".into())
    } else {
        Ok(())
    }
}
fn open_reader(path: &Path) -> Option<Connection> {
    Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .ok()
}
struct ReadRows<'a, 'b> {
    start: Instant,
    synced_at: i64,
    mode: &'a str,
    cycle: Option<&'a str>,
    insert: Option<&'b mut Statement<'a>>,
}
#[derive(Clone, Copy)]
struct Counts {
    source: usize,
    valid: usize,
    skipped: usize,
    bytes: u64,
}
impl<'de> Visitor<'de> for ReadRows<'_, '_> {
    type Value = Counts;
    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("one JSON object with string player nicknames")
    }
    fn visit_map<M: MapAccess<'de>>(mut self, mut map: M) -> std::result::Result<Counts, M::Error> {
        let mut counts = Counts {
            source: 0,
            valid: 0,
            skipped: 0,
            bytes: 0,
        };
        while let Some((raw, name)) = map.next_entry::<String, String>()? {
            counts.source += 1;
            if counts.source.is_multiple_of(1000) {
                deadline(self.start).map_err(M::Error::custom)?;
            }
            let valid = arena::number(&raw).filter(|n| {
                n.is_finite() && n.fract() == 0.0 && (1.0..=9_007_199_254_740_991.0).contains(n)
            });
            let name = config::trim(&name);
            let Some(aid) = valid.filter(|_| {
                (1..=15).contains(&name.len())
                    && name
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
            }) else {
                counts.skipped += 1;
                continue;
            };
            if let Some(insert) = self.insert.as_deref_mut() {
                let lower = name.to_ascii_lowercase();
                if self.mode == "regular" {
                    insert.execute(params![aid as i64, name, lower, self.synced_at])
                } else {
                    insert.execute(params![
                        self.cycle.unwrap_or(self.mode),
                        aid as i64,
                        name,
                        lower,
                        self.synced_at
                    ])
                }
                .map_err(M::Error::custom)?;
            }
            counts.valid += 1;
        }
        Ok(counts)
    }
}
enum Input {
    Memory(Vec<u8>),
    Disk { spool: Spool, gzip: bool },
}

struct Spool {
    file: Option<File>,
    path: PathBuf,
}
impl Spool {
    fn create(db: &Path) -> io::Result<Self> {
        let directory = env::var_os("SQLITE_TMPDIR")
            .filter(|p| !p.is_empty())
            .map(PathBuf::from)
            .or_else(|| db.parent().filter(|p| p.is_dir()).map(PathBuf::from))
            .unwrap_or_else(env::temp_dir);
        let id = (std::process::id(), crate::now_ms());
        for attempt in 0..10 {
            let path = directory.join(format!(".tarkov-nickname-{}-{}-{attempt}.part", id.0, id.1));
            let mut opts = OpenOptions::new();
            opts.create_new(true).read(true).write(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                opts.mode(0o600);
            }
            match opts.open(&path) {
                Ok(file) => {
                    // Linux can unlink an open file, ensuring a hard-killed
                    // worker doesn't leave a large spool on the data volume.
                    #[cfg(unix)]
                    fs::remove_file(&path)?;
                    return Ok(Self {
                        file: Some(file),
                        path,
                    });
                }
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e),
            }
        }
        Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "nickname spool name unavailable",
        ))
    }
}
impl Drop for Spool {
    fn drop(&mut self) {
        drop(self.file.take());
        let _ = fs::remove_file(&self.path);
    }
}
struct Limit<R> {
    reader: R,
    count: u64,
    token: usize,
    in_string: bool,
    escaped: bool,
}
impl<R: Read> Read for Limit<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let allowed = (SPOOLED_MAX_BYTES + 1 - self.count).min(buf.len() as u64) as usize;
        let size = self.reader.read(&mut buf[..allowed])?;
        self.count += size as u64;
        if self.count > SPOOLED_MAX_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "decoded index exceeds 512 MiB",
            ));
        }
        // serde needs one token at a time; even a malformed giant nickname
        // must not grow an unbounded allocation while parsing the spool.
        for &byte in &buf[..size] {
            if self.in_string {
                self.token += 1;
                if self.token > 16 * 1024 {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "index string exceeds 16 KiB",
                    ));
                }
                if self.escaped {
                    self.escaped = false;
                } else if byte == b'\\' {
                    self.escaped = true;
                } else if byte == b'"' {
                    self.in_string = false;
                }
            } else if byte == b'"' {
                self.token = 0;
                self.in_string = true;
            }
        }
        Ok(size)
    }
}
fn parse(input: &Input, reader: ReadRows<'_, '_>) -> Result<Counts> {
    match input {
        Input::Memory(bytes) => {
            let original_size = bytes.len() as u64;
            let bytes = bytes.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(bytes);
            let mut de = serde_json::Deserializer::from_slice(bytes);
            let mut result = de.deserialize_map(reader)?;
            de.end()?;
            result.bytes = original_size;
            Ok(result)
        }
        Input::Disk { spool, gzip } => {
            let mut file = spool
                .file
                .as_ref()
                .expect("spool survives publication")
                .try_clone()?;
            file.rewind()?;
            let decoded: Box<dyn Read> = if *gzip {
                Box::new(MultiGzDecoder::new(file))
            } else {
                Box::new(file)
            };
            let mut limit = Limit {
                reader: decoded,
                count: 0,
                token: 0,
                in_string: false,
                escaped: false,
            };
            let mut buffered = BufReader::with_capacity(64 * 1024, &mut limit);
            use std::io::BufRead;
            if buffered.fill_buf()?.starts_with(&[0xef, 0xbb, 0xbf]) {
                buffered.consume(3);
            }
            let mut de = serde_json::Deserializer::from_reader(buffered);
            let mut result = de.deserialize_map(reader)?;
            de.end()?;
            result.bytes = limit.count;
            Ok(result)
        }
    }
}
fn verify(old: usize, new: usize) -> Result<()> {
    if new == 0 {
        return Err("index contains no valid players".into());
    }
    if new.saturating_mul(2) < old {
        return Err(format!("index appears truncated: {new} rows would replace {old}").into());
    }
    Ok(())
}
fn writer(path: &Path) -> Result<Connection> {
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent)?;
    }
    let db = Connection::open(path)?;
    db.busy_timeout(Duration::from_millis(250))?;
    db.execute_batch("PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL;")?;
    Ok(db)
}
struct Publication<'a> {
    source: &'a Url,
    etag: Option<&'a str>,
    last_modified: Option<&'a str>,
    input: &'a Input,
    synced_at: i64,
    start: Instant,
}
fn publish(idx: &Index, path: &Path, job: Publication<'_>, dry: bool) -> Result<Value> {
    deadline(job.start)?;
    let table = &idx.table;
    let mode = idx.mode;
    if dry {
        let counts = parse(
            job.input,
            ReadRows {
                start: job.start,
                synced_at: job.synced_at,
                mode,
                cycle: idx.cycle.as_deref(),
                insert: None,
            },
        )?;
        let old = open_reader(path)
            .and_then(|db| idx.count(&db, table).ok())
            .unwrap_or_default();
        verify(old, counts.valid)?;
        return Ok(summary(&job, counts, counts.valid, dry));
    }
    if let Some(cycle) = &idx.cycle {
        return publish_seasonal(idx, path, job, cycle);
    }
    let mut db = writer(path)?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let staging = &idx.next;
    let previous = &idx.previous;
    let meta = &idx.meta;
    tx.execute_batch(&format!(
        "{active}{staged}
       CREATE TABLE IF NOT EXISTS {meta}(key TEXT PRIMARY KEY,value TEXT NOT NULL);
       DELETE FROM {staging};",
        active = idx.create(table),
        staged = idx.create(staging)
    ))?;
    let old = idx.count(&tx, table)?;
    let counts = {
        let sql = if idx.regular() {
            format!(
                "INSERT OR REPLACE INTO {staging}(aid,nickname,nickname_lower,synced_at) VALUES (?1,?2,?3,?4)"
            )
        } else {
            format!(
                "INSERT OR REPLACE INTO {staging}(mode,aid,nickname,nickname_lower,synced_at) VALUES (?1,?2,?3,?4,?5)"
            )
        };
        let mut stmt = tx.prepare(&sql)?;
        parse(
            job.input,
            ReadRows {
                start: job.start,
                synced_at: job.synced_at,
                mode,
                cycle: idx.cycle.as_deref(),
                insert: Some(&mut stmt),
            },
        )?
    };
    let inserted = idx.count(&tx, staging)?;
    verify(old, inserted)?;
    if idx.regular() {
        if idx.exists(&tx, "players")? {
            tx.execute(
                &format!(
                    "INSERT OR IGNORE INTO {staging}(aid,nickname,nickname_lower,synced_at)
                SELECT i.aid,i.nickname,i.nickname_lower,i.synced_at FROM {table} i
                WHERE EXISTS(SELECT 1 FROM players p WHERE p.aid=i.aid)"
                ),
                [],
            )?;
        }
    } else if idx.exists(&tx, "mode_players")? {
        tx.execute(&format!("INSERT OR IGNORE INTO {staging}(mode,aid,nickname,nickname_lower,synced_at)
          SELECT i.mode,i.aid,i.nickname,i.nickname_lower,i.synced_at
          FROM {table} i WHERE i.mode=?1 AND EXISTS(SELECT 1 FROM mode_players p WHERE p.mode=i.mode AND p.aid=i.aid)"),[mode])?;
    }
    let columns = idx.index_columns();
    if old != 0 {
        tx.execute_batch(&format!(
            "DROP TABLE IF EXISTS {previous}; ALTER TABLE {table} RENAME TO {previous};
           DROP INDEX IF EXISTS idx_{table}_nickname_lower;
           CREATE INDEX idx_{previous}_nickname_lower ON {previous}({columns});"
        ))?;
    } else {
        tx.execute_batch(&format!("DROP TABLE {table};"))?;
    }
    tx.execute_batch(&format!(
        "ALTER TABLE {staging} RENAME TO {table};
       CREATE INDEX idx_{table}_nickname_lower ON {table}({columns});"
    ))?;
    write_metadata(idx, &tx, &job, counts, idx.count(&tx, table)?)?;
    deadline(job.start)?;
    tx.commit()?;
    Ok(summary(&job, counts, inserted, false))
}
// Seasonal snapshots also contain archived cycles. Never rename an entire
// directory here and never rewrite the progression schema.
fn publish_seasonal(idx: &Index, path: &Path, job: Publication<'_>, cycle: &str) -> Result<Value> {
    let mut db = writer(path)?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    for table in [&idx.table, &idx.next, &idx.previous] {
        tx.execute_batch(&format!("CREATE TABLE IF NOT EXISTS {table} (cycle_id TEXT NOT NULL,aid INTEGER NOT NULL,
            nickname TEXT NOT NULL,nickname_lower TEXT NOT NULL,synced_at INTEGER NOT NULL,PRIMARY KEY(cycle_id,aid));"))?;
    }
    tx.execute_batch("CREATE INDEX IF NOT EXISTS idx_seasonal_player_index_name ON seasonal_player_index(cycle_id,nickname_lower,aid);
        CREATE INDEX IF NOT EXISTS idx_seasonal_player_index_previous_name ON seasonal_player_index_previous(cycle_id,nickname_lower,aid);
        CREATE TABLE IF NOT EXISTS seasonal_player_index_meta(cycle_id TEXT NOT NULL,key TEXT NOT NULL,value TEXT NOT NULL,PRIMARY KEY(cycle_id,key));")?;
    let old = idx.count(&tx, &idx.table)?;
    tx.execute(
        "DELETE FROM seasonal_player_index_next WHERE cycle_id=?1",
        [cycle],
    )?;
    let mut stmt=tx.prepare("INSERT OR REPLACE INTO seasonal_player_index_next(cycle_id,aid,nickname,nickname_lower,synced_at) VALUES (?1,?2,?3,?4,?5)")?;
    let counts = parse(
        job.input,
        ReadRows {
            start: job.start,
            synced_at: job.synced_at,
            mode: idx.mode,
            cycle: Some(cycle),
            insert: Some(&mut stmt),
        },
    )?;
    drop(stmt);
    let inserted = idx.count(&tx, &idx.next)?;
    verify(old, inserted)?;
    tx.execute("INSERT OR IGNORE INTO seasonal_player_index_next (cycle_id,aid,nickname,nickname_lower,synced_at)
      SELECT i.cycle_id,i.aid,i.nickname,i.nickname_lower,i.synced_at FROM seasonal_player_index i
      WHERE i.cycle_id=?1 AND EXISTS(SELECT 1 FROM player_profiles p WHERE p.mode='seasonal' AND p.cycle_id=i.cycle_id AND p.aid=i.aid)",[cycle])?;
    if old != 0 {
        tx.execute(
            "DELETE FROM seasonal_player_index_previous WHERE cycle_id=?1",
            [cycle],
        )?;
        tx.execute("INSERT INTO seasonal_player_index_previous (cycle_id,aid,nickname,nickname_lower,synced_at) SELECT cycle_id,aid,nickname,nickname_lower,synced_at FROM seasonal_player_index WHERE cycle_id=?1",[cycle])?;
    }
    tx.execute(
        "DELETE FROM seasonal_player_index WHERE cycle_id=?1",
        [cycle],
    )?;
    tx.execute("INSERT INTO seasonal_player_index (cycle_id,aid,nickname,nickname_lower,synced_at) SELECT cycle_id,aid,nickname,nickname_lower,synced_at FROM seasonal_player_index_next WHERE cycle_id=?1",[cycle])?;
    tx.execute(
        "DELETE FROM seasonal_player_index_next WHERE cycle_id=?1",
        [cycle],
    )?;
    write_metadata(idx, &tx, &job, counts, idx.count(&tx, &idx.table)?)?;
    deadline(job.start)?;
    tx.commit()?;
    let mut report = summary(&job, counts, inserted, false);
    report["cycleId"] = json!(cycle);
    Ok(report)
}

fn write_metadata(
    idx: &Index,
    tx: &Connection,
    job: &Publication<'_>,
    counts: Counts,
    final_rows: usize,
) -> Result<()> {
    for (key, value) in [
        ("synced_at", job.synced_at.to_string()),
        ("source_url", job.source.to_string()),
        ("row_count", final_rows.to_string()),
        ("source_rows", counts.source.to_string()),
        ("skipped", counts.skipped.to_string()),
        ("bytes", counts.bytes.to_string()),
        ("duration_ms", job.start.elapsed().as_millis().to_string()),
        ("last_poll_at", crate::now_ms().to_string()),
        ("last_status", "updated".to_owned()),
    ] {
        idx.set(tx, key, Some(&value))?;
    }
    idx.set(tx, "etag", job.etag)?;
    idx.set(tx, "last_modified", job.last_modified)?;
    Ok(())
}

fn summary(job: &Publication<'_>, counts: Counts, inserted: usize, dry: bool) -> Value {
    json!({"sourceRows":counts.source,"inserted":inserted,"skipped":counts.skipped,"bytes":counts.bytes,
     "unchanged":false,"dryRun":dry,"url":job.source.as_str(),"durationMs":job.start.elapsed().as_millis()})
}
fn seasonal_index_url(configured: &str) -> Result<Url> {
    Ok(Url::parse(
        &configured.trim().replace("{mode}", "pvp-season"),
    )?)
}

#[tokio::main(flavor = "current_thread")]
pub async fn run(args: &[String]) -> Result<Value> {
    let start = Instant::now();
    let Some(mode) = args.first() else {
        return Err(
            "usage: sync-nickname-index regular|pve|arena|seasonal [--force] [--dry-run]".into(),
        );
    };
    let mode = match mode.as_str() {
        "regular" => "regular",
        "pve" => "pve",
        "arena" => "arena",
        "seasonal" => "seasonal",
        _ => return Err("invalid nickname index mode".into()),
    };
    let mut dry = false;
    let mut force = false;
    let mut fixture = None;
    let mut flags = args[1..].iter();
    while let Some(flag) = flags.next() {
        match flag.as_str() {
            "--dry-run" => dry = true,
            "--force" => force = true,
            "--url" if mode == "seasonal" && fixture.is_none() => {
                let raw = flags
                    .next()
                    .ok_or("--url requires a loopback fixture URL")?;
                let url = Url::parse(raw)?;
                if url.scheme() != "http"
                    || !url
                        .host_str()
                        .is_some_and(|s| matches!(s, "127.0.0.1" | "[::1]"))
                    || !validate_origin(&url)
                {
                    return Err("--url is restricted to local Seasonal fixtures".into());
                }
                fixture = Some(url);
            }
            _ => return Err("unknown nickname index option".into()),
        }
    }
    let (path, url, cycle) = if mode == "seasonal" {
        let mut values = env::vars().collect::<std::collections::HashMap<_, _>>();
        if values.get("SEASONAL_COLLECTION_SOURCE").map(String::as_str) != Some("json_feed") {
            return Err("Seasonal JSON feed is not collector-ready".into());
        }
        // Public rollout and collector admission deliberately differ. The
        // collector may warm a valid feed before any public route is enabled.
        values.insert("SEASONAL_ENABLED".to_owned(), "true".to_owned());
        let collector = config::Config::from_map(&values);
        let cycle = collector
            .cycle
            .as_deref()
            .filter(|id| collector.ready(id, crate::now_ms()))
            .ok_or("Seasonal JSON feed is not collector-ready")?
            .to_owned();
        let db_path = ["PROGRESSION_SQLITE_PATH", "PROGRESSION_DB_PATH"]
            .iter()
            .find_map(|name| env::var_os(name).filter(|p| !p.is_empty()))
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("/data/progression.db"));
        let initialized = open_reader(&db_path).is_some_and(|db| {
            db.prepare("SELECT aid,mode,cycle_id FROM player_profiles LIMIT 0")
                .is_ok()
        });
        if !initialized && !dry {
            return Err("Seasonal progression storage must already be initialized".into());
        }
        let source = values
            .get("SEASONAL_PROFILE_INDEX_URL")
            .ok_or("Seasonal index URL is missing")?;
        let url = match fixture {
            Some(url) => url,
            None => seasonal_index_url(source)?,
        };
        (db_path, url, Some(cycle))
    } else {
        let path = env::var_os("SQLITE_PATH")
            .filter(|p| !p.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("/data/players.db"));
        let (key, upstream) = match mode {
            "regular" => ("PLAYER_INDEX_URL", "profile"),
            "pve" => ("PVE_PLAYER_INDEX_URL", "pve"),
            _ => ("ARENA_PLAYER_INDEX_URL", "arena"),
        };
        let url = Url::parse(
            &env::var(key)
                .ok()
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| format!("https://players.tarkov.dev/{upstream}/index.json")),
        )?;
        (path, url, None)
    };
    if !validate_origin(&url) {
        return Err("expected HTTPS nickname source (or local HTTP fixture)".into());
    }
    let _ = rustls::crypto::ring::default_provider().install_default();
    let origin = url.origin();
    let client = reqwest::Client::builder()
        .user_agent("tarkovstats.ru")
        .timeout(REQUEST_BUDGET)
        .redirect(reqwest::redirect::Policy::custom(move |attempt| {
            if attempt.previous().len() < 5
                && attempt.url().origin() == origin
                && validate_origin(attempt.url())
            {
                attempt.follow()
            } else {
                attempt.stop()
            }
        }))
        .build()?;
    let idx = Index::new(mode, cycle);
    let mut request_url = url.clone();
    if idx.cycle.is_some() {
        let pairs = url
            .query_pairs()
            .filter(|(k, _)| k != "v")
            .collect::<Vec<_>>();
        request_url
            .query_pairs_mut()
            .clear()
            .extend_pairs(pairs)
            .append_pair("v", &(crate::now_ms() / (15 * 60_000)).to_string());
    }
    let mut request = client
        .get(request_url)
        .header(header::ACCEPT, "application/json")
        .header(header::ACCEPT_ENCODING, "identity");
    let mut conditional = false;
    if !force
        && let Some(reader) = open_reader(&path)
        && idx.count(&reader, &idx.table).unwrap_or_default() > 0
        && idx.get(&reader, "source_url").as_deref() == Some(url.as_str())
    {
        for (key, field) in [
            ("etag", header::IF_NONE_MATCH),
            ("last_modified", header::IF_MODIFIED_SINCE),
        ] {
            if let Some(value) = idx.get(&reader, key).filter(|s| !s.is_empty()) {
                request = request.header(field, value);
                conditional = true;
            }
        }
    }
    let mut response = request.send().await?;
    if response.status() == StatusCode::NOT_MODIFIED {
        if !conditional {
            return Err("unexpected 304 for an empty or forced nickname index".into());
        }
        if !dry {
            let mut db = writer(&path)?;
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            if idx.count(&tx, &idx.table)? == 0
                || idx.get(&tx, "source_url").as_deref() != Some(url.as_str())
            {
                return Err("nickname index changed during conditional request".into());
            }
            idx.set(&tx, "last_poll_at", Some(&crate::now_ms().to_string()))?;
            idx.set(&tx, "last_status", Some("unchanged"))?;
            idx.set(
                &tx,
                "duration_ms",
                Some(&start.elapsed().as_millis().to_string()),
            )?;
            deadline(start)?;
            tx.commit()?;
        }
        return Ok(
            json!({"unchanged":true,"dryRun":dry,"url":url.as_str(),"durationMs":start.elapsed().as_millis()}),
        );
    }
    if !response.status().is_success() {
        return Err(format!("index download failed: HTTP {}", response.status().as_u16()).into());
    }
    let headers = response.headers().clone();
    let wire_encoding = headers
        .get(header::CONTENT_ENCODING)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("identity");
    if !matches!(wire_encoding, "identity" | "gzip") {
        return Err("unsupported index content encoding".into());
    }
    let input = if idx.regular() || idx.cycle.is_some() {
        let mut spool = Spool::create(&path)?;
        let file = spool.file.as_mut().expect("open index spool");
        let mut size = 0u64;
        while let Some(chunk) = response.chunk().await? {
            size = size.saturating_add(chunk.len() as u64);
            if size > SPOOLED_MAX_BYTES {
                return Err("index download exceeds 512 MiB".into());
            }
            deadline(start)?;
            file.write_all(&chunk)?;
        }
        Input::Disk {
            spool,
            gzip: wire_encoding == "gzip",
        }
    } else {
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await? {
            if bytes.len().saturating_add(chunk.len()) > MAX_BYTES {
                return Err("index download exceeds 128 MiB".into());
            }
            deadline(start)?;
            bytes.extend_from_slice(&chunk);
        }
        if wire_encoding == "gzip" {
            let mut decoded = Vec::new();
            MultiGzDecoder::new(bytes.as_slice())
                .take(MAX_BYTES as u64 + 1)
                .read_to_end(&mut decoded)?;
            if decoded.len() > MAX_BYTES {
                return Err("decoded index exceeds 128 MiB".into());
            }
            bytes = decoded;
        }
        Input::Memory(bytes)
    };
    // The network is finished before opening a write transaction. A parse,
    // truncation, SQLite or deadline error rolls staging/rotation back together.
    let value = |key| {
        headers
            .get(key)
            .and_then(|v| v.to_str().ok())
            .filter(|s| !s.is_empty())
    };
    publish(
        &idx,
        &path,
        Publication {
            source: &url,
            etag: value(header::ETAG),
            last_modified: value(header::LAST_MODIFIED),
            input: &input,
            synced_at: crate::now_ms(),
            start,
        },
        dry,
    )
}

#[cfg(test)]
mod seasonal_index_url_tests {
    use super::*;

    #[test]
    fn resolves_the_legacy_configured_mode_before_requesting_the_index() {
        let url =
            seasonal_index_url(" https://players.tarkov.dev/{mode}/index.json?lang=ru ").unwrap();
        assert_eq!(
            url.as_str(),
            "https://players.tarkov.dev/pvp-season/index.json?lang=ru"
        );
        assert_eq!(
            seasonal_index_url("https://players.tarkov.dev/pvp-season/index.json")
                .unwrap()
                .path(),
            "/pvp-season/index.json"
        );
    }
}
