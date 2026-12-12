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
    io::Read,
    path::Path,
    time::{Duration, Instant},
};
use url::Url;

type Result<T> = std::result::Result<T, Box<dyn Error>>;
const MAX_BYTES: usize = 128 * 1024 * 1024;
const REQUEST_BUDGET: Duration = Duration::from_secs(30);

struct Index {
    mode: &'static str,
    table: String,
    next: String,
    previous: String,
    meta: String,
}
impl Index {
    fn new(mode: &'static str) -> Self {
        let table = format!("{mode}_player_index");
        Self {
            next: format!("{table}_next"),
            previous: format!("{table}_previous"),
            meta: format!("{table}_meta"),
            mode,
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
        db.query_row(
            &format!("SELECT value FROM {} WHERE key=?1", self.meta),
            [key],
            |r| r.get(0),
        )
        .ok()
    }
    fn set(&self, db: &Connection, key: &str, value: Option<&str>) -> rusqlite::Result<()> {
        if let Some(value) = value {
            db.execute(&format!("INSERT INTO {} (key,value) VALUES (?1,?2) ON CONFLICT(key) DO UPDATE SET value=excluded.value",self.meta),params![key,value])?;
        } else {
            db.execute(&format!("DELETE FROM {} WHERE key=?1", self.meta), [key])?;
        }
        Ok(())
    }
    fn count(&self, db: &Connection, table: &str) -> rusqlite::Result<usize> {
        db.query_row(
            &format!("SELECT COUNT(*) FROM {table} WHERE mode=?1"),
            [self.mode],
            |r| r.get::<_, i64>(0).map(|n| n as usize),
        )
    }
    fn create(&self, name: &str) -> String {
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
    insert: Option<&'b mut Statement<'a>>,
}
#[derive(Clone, Copy)]
struct Counts {
    source: usize,
    valid: usize,
    skipped: usize,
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
                insert
                    .execute(params![
                        self.mode,
                        aid as i64,
                        name,
                        name.to_ascii_lowercase(),
                        self.synced_at
                    ])
                    .map_err(M::Error::custom)?;
            }
            counts.valid += 1;
        }
        Ok(counts)
    }
}
fn parse(bytes: &[u8], reader: ReadRows<'_, '_>) -> Result<Counts> {
    let bytes = bytes.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(bytes);
    let mut de = serde_json::Deserializer::from_slice(bytes);
    let result = de.deserialize_map(reader)?;
    de.end()?;
    Ok(result)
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
    bytes: &'a [u8],
    synced_at: i64,
    start: Instant,
}
fn publish(idx: &Index, path: &Path, job: Publication<'_>, dry: bool) -> Result<Value> {
    deadline(job.start)?;
    let table = &idx.table;
    let mode = idx.mode;
    if dry {
        let counts = parse(
            job.bytes,
            ReadRows {
                start: job.start,
                synced_at: job.synced_at,
                mode,
                insert: None,
            },
        )?;
        let old = open_reader(path)
            .and_then(|db| idx.count(&db, table).ok())
            .unwrap_or_default();
        verify(old, counts.valid)?;
        return Ok(summary(&job, counts, counts.valid, dry));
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
        let mut stmt = tx.prepare(&format!(
            "INSERT OR REPLACE INTO {staging}(mode,aid,nickname,nickname_lower,synced_at)
          VALUES (?1,?2,?3,?4,?5)"
        ))?;
        parse(
            job.bytes,
            ReadRows {
                start: job.start,
                synced_at: job.synced_at,
                mode,
                insert: Some(&mut stmt),
            },
        )?
    };
    let inserted = idx.count(&tx, staging)?;
    verify(old, inserted)?;
    if idx.exists(&tx, "mode_players")? {
        tx.execute(&format!("INSERT OR IGNORE INTO {staging}(mode,aid,nickname,nickname_lower,synced_at)
          SELECT i.mode,i.aid,i.nickname,i.nickname_lower,i.synced_at
          FROM {table} i WHERE i.mode=?1 AND EXISTS(SELECT 1 FROM mode_players p WHERE p.mode=i.mode AND p.aid=i.aid)"),[mode])?;
    }
    if old != 0 {
        tx.execute_batch(&format!(
            "DROP TABLE IF EXISTS {previous}; ALTER TABLE {table} RENAME TO {previous};
           DROP INDEX IF EXISTS idx_{table}_nickname_lower;
           CREATE INDEX idx_{previous}_nickname_lower ON {previous}(mode,nickname_lower,aid);"
        ))?;
    } else {
        tx.execute_batch(&format!("DROP TABLE {table};"))?;
    }
    tx.execute_batch(&format!(
        "ALTER TABLE {staging} RENAME TO {table};
       CREATE INDEX idx_{table}_nickname_lower ON {table}(mode,nickname_lower,aid);"
    ))?;
    for (key, value) in [
        ("synced_at", job.synced_at.to_string()),
        ("source_url", job.source.to_string()),
        ("row_count", idx.count(&tx, table)?.to_string()),
        ("source_rows", counts.source.to_string()),
        ("skipped", counts.skipped.to_string()),
        ("bytes", job.bytes.len().to_string()),
        ("duration_ms", job.start.elapsed().as_millis().to_string()),
        ("last_poll_at", crate::now_ms().to_string()),
        ("last_status", "updated".to_owned()),
    ] {
        idx.set(&tx, key, Some(&value))?;
    }
    idx.set(&tx, "etag", job.etag)?;
    idx.set(&tx, "last_modified", job.last_modified)?;
    deadline(job.start)?;
    tx.commit()?;
    Ok(summary(&job, counts, inserted, false))
}
fn summary(job: &Publication<'_>, counts: Counts, inserted: usize, dry: bool) -> Value {
    json!({"sourceRows":counts.source,"inserted":inserted,"skipped":counts.skipped,"bytes":job.bytes.len(),
     "unchanged":false,"dryRun":dry,"url":job.source.as_str(),"durationMs":job.start.elapsed().as_millis()})
}
#[tokio::main(flavor = "current_thread")]
pub async fn run(args: &[String]) -> Result<Value> {
    let start = Instant::now();
    let Some(mode) = args.first() else {
        return Err("usage: sync-nickname-index pve|arena [--force] [--dry-run]".into());
    };
    let mode = match mode.as_str() {
        "pve" => "pve",
        "arena" => "arena",
        _ => return Err("invalid nickname index mode".into()),
    };
    if args[1..]
        .iter()
        .any(|a| !matches!(a.as_str(), "--force" | "--dry-run"))
    {
        return Err("unknown nickname index option".into());
    }
    let dry = args[1..].iter().any(|a| a == "--dry-run");
    let force = args[1..].iter().any(|a| a == "--force");
    let path = env::var_os("SQLITE_PATH")
        .filter(|p| !p.is_empty())
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| "/data/players.db".into());
    let key = if mode == "pve" {
        "PVE_PLAYER_INDEX_URL"
    } else {
        "ARENA_PLAYER_INDEX_URL"
    };
    let url = Url::parse(
        &env::var(key)
            .ok()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| format!("https://players.tarkov.dev/{mode}/index.json")),
    )?;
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
    let idx = Index::new(mode);
    let mut request = client
        .get(url.clone())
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
            bytes: &bytes,
            synced_at: crate::now_ms(),
            start,
        },
        dry,
    )
}
