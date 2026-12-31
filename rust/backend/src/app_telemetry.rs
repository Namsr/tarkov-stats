use axum::{
    Extension, Json, Router,
    extract::{DefaultBodyLimit, Query, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::sync::Semaphore;
mod daily;
mod runtime;

// Storage format 1 codebooks use one-based ordinals. Never reorder or remove
// existing entries (including telemetry_weapons_v1.txt). Append compatible
// additions only, or introduce a new archive version and decoder.
const MAPS: &[&str] = &[
    "streets",
    "customs",
    "woods",
    "factory",
    "interchange",
    "shoreline",
    "reserve",
    "lighthouse",
    "ground-zero",
    "labs",
    "labyrinth",
    "terminal",
    "icebreaker",
    "end-of-the-line",
];
const XP_FIELDS: &[&str] = &[
    "combat",
    "eliminations",
    "headshots",
    "streak",
    "heavy_damage",
    "exploration",
    "exit",
    "healing",
    "treatment",
    "food",
    "drink",
    "looting",
    "search",
    "items",
    "base",
    "bonus_pct",
];
const MODES: &[&str] = &["regular", "pve", "seasonal"];
const OUTCOMES: &[&str] = &["survived", "killed", "runner", "left", "missing", "unknown"];
const ROLES: &[&str] = &["pmc", "scav"];
const FACTIONS: &[&str] = &[
    "SCAV",
    "BEAR",
    "USEC",
    "PMC",
    "UNTAR",
    "BOSS",
    "SNIPER",
    "RAIDER",
    "GUARD",
    "ROGUE",
    "CULTIST",
    "BLACK_DIVISION",
    "INFECTED",
    "GOON",
    "UNKNOWN",
    "RUAF",
    "SMUGGLER",
];
const ZONES: &[&str] = &[
    "eyes",
    "neck",
    "head_neck",
    "thorax_neck",
    "throat",
    "head_throat",
    "thorax_throat",
    "body",
    "top",
    "jaw",
    "ears",
    "nape",
    "face",
    "head",
    "groin",
    "buttocks",
    "thorax_back",
    "stomach_back",
    "thorax_front",
    "stomach_front",
    "thorax_left",
    "stomach_left",
    "thorax_right",
    "stomach_right",
    "thorax",
    "stomach",
    "left_arm",
    "right_arm",
    "left_leg",
    "right_leg",
    "arm",
    "leg",
    "left_pit",
    "right_pit",
    "pit",
];
const MAX_BODY: usize = 512 * 1024;
const DAY: i64 = 86_400_000;
const DB_ID: i64 = 0x54415032;
const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS store_identity(slot INTEGER PRIMARY KEY CHECK(slot=1),id BLOB NOT NULL CHECK(length(id)=16));
INSERT OR IGNORE INTO store_identity VALUES(1,randomblob(16));
CREATE TABLE IF NOT EXISTS installations(id BLOB PRIMARY KEY,hash BLOB NOT NULL, revoked INTEGER NOT NULL DEFAULT 0) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS registration_daily(day INTEGER PRIMARY KEY, registrations INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS received_daily(install BLOB, day INTEGER, accepted INTEGER NOT NULL, PRIMARY KEY(install,day)) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS received_global(day INTEGER PRIMARY KEY, accepted INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS raids(
 install BLOB NOT NULL REFERENCES installations(id), id BLOB NOT NULL,
 revision INTEGER NOT NULL, day INTEGER NOT NULL, map INTEGER NOT NULL, mode INTEGER NOT NULL, cycle TEXT NOT NULL,
 known_outcome INTEGER NOT NULL, survived INTEGER NOT NULL, killed INTEGER NOT NULL, kills INTEGER NOT NULL, known_kills INTEGER NOT NULL,
 fingerprint BLOB NOT NULL, data BLOB NOT NULL,
 PRIMARY KEY(install,id)) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS daily_facts(
 day INTEGER NOT NULL,mode INTEGER NOT NULL,map INTEGER NOT NULL,install BLOB NOT NULL,id BLOB NOT NULL,
 cycle TEXT NOT NULL,role INTEGER NOT NULL,party INTEGER,outcome INTEGER,xp INTEGER,level INTEGER,
 damage INTEGER,kills INTEGER,shots INTEGER,hits INTEGER,heads INTEGER NOT NULL,zones INTEGER NOT NULL,weapons BLOB NOT NULL,
 PRIMARY KEY(day,mode,map,install,id)) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS counts(
 install BLOB NOT NULL, day INTEGER NOT NULL, map INTEGER NOT NULL,mode INTEGER NOT NULL,cycle TEXT NOT NULL,
 raids INTEGER NOT NULL, known_outcome INTEGER NOT NULL,survived INTEGER NOT NULL,killed INTEGER NOT NULL,kills INTEGER NOT NULL,known_kills INTEGER NOT NULL,
 PRIMARY KEY(install,day,map,mode,cycle)) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS counts_day ON counts(day,mode,map,cycle);
CREATE INDEX IF NOT EXISTS counts_scope ON counts(mode,cycle,map,install);
CREATE TABLE IF NOT EXISTS scope_counts(install BLOB NOT NULL,mode INTEGER NOT NULL,map INTEGER NOT NULL,cycle TEXT NOT NULL,raids INTEGER NOT NULL,known_outcome INTEGER NOT NULL,survived INTEGER NOT NULL,killed INTEGER NOT NULL,kills INTEGER NOT NULL,known_kills INTEGER NOT NULL,PRIMARY KEY(install,mode,map,cycle)) WITHOUT ROWID;
CREATE TRIGGER IF NOT EXISTS scope_counts_insert AFTER INSERT ON counts BEGIN
INSERT INTO scope_counts VALUES(new.install,new.mode,new.map,new.cycle,new.raids,new.known_outcome,new.survived,new.killed,new.kills,new.known_kills) ON CONFLICT(install,mode,map,cycle) DO UPDATE SET raids=raids+excluded.raids,known_outcome=known_outcome+excluded.known_outcome,survived=survived+excluded.survived,killed=killed+excluded.killed,kills=kills+excluded.kills,known_kills=known_kills+excluded.known_kills;
DELETE FROM scope_counts WHERE raids=0 AND install=new.install AND mode=new.mode AND map=new.map AND cycle=new.cycle; END;
CREATE TRIGGER IF NOT EXISTS scope_counts_update AFTER UPDATE ON counts BEGIN
INSERT INTO scope_counts VALUES(new.install,new.mode,new.map,new.cycle,new.raids-old.raids,new.known_outcome-old.known_outcome,new.survived-old.survived,new.killed-old.killed,new.kills-old.kills,new.known_kills-old.known_kills) ON CONFLICT(install,mode,map,cycle) DO UPDATE SET raids=raids+excluded.raids,known_outcome=known_outcome+excluded.known_outcome,survived=survived+excluded.survived,killed=killed+excluded.killed,kills=kills+excluded.kills,known_kills=known_kills+excluded.known_kills;
DELETE FROM scope_counts WHERE raids=0 AND install=new.install AND mode=new.mode AND map=new.map AND cycle=new.cycle; END;
CREATE TRIGGER IF NOT EXISTS scope_counts_delete AFTER DELETE ON counts BEGIN
INSERT INTO scope_counts VALUES(old.install,old.mode,old.map,old.cycle,-old.raids,-old.known_outcome,-old.survived,-old.killed,-old.kills,-old.known_kills) ON CONFLICT(install,mode,map,cycle) DO UPDATE SET raids=raids+excluded.raids,known_outcome=known_outcome+excluded.known_outcome,survived=survived+excluded.survived,killed=killed+excluded.killed,kills=kills+excluded.kills,known_kills=known_kills+excluded.known_kills;
DELETE FROM scope_counts WHERE raids=0 AND install=old.install AND mode=old.mode AND map=old.map AND cycle=old.cycle; END;
CREATE TABLE IF NOT EXISTS global_daily(day INTEGER NOT NULL,mode INTEGER NOT NULL,map INTEGER NOT NULL,cycle TEXT NOT NULL,raids INTEGER NOT NULL,known_outcome INTEGER NOT NULL,survived INTEGER NOT NULL,killed INTEGER NOT NULL,kills INTEGER NOT NULL,known_kills INTEGER NOT NULL,PRIMARY KEY(day,mode,map,cycle)) WITHOUT ROWID;
CREATE TRIGGER IF NOT EXISTS global_daily_insert AFTER INSERT ON counts BEGIN
INSERT INTO global_daily VALUES(new.day,new.mode,new.map,new.cycle,new.raids,new.known_outcome,new.survived,new.killed,new.kills,new.known_kills) ON CONFLICT(day,mode,map,cycle) DO UPDATE SET raids=raids+excluded.raids,known_outcome=known_outcome+excluded.known_outcome,survived=survived+excluded.survived,killed=killed+excluded.killed,kills=kills+excluded.kills,known_kills=known_kills+excluded.known_kills;
DELETE FROM global_daily WHERE raids=0 AND day=new.day AND mode=new.mode AND map=new.map AND cycle=new.cycle; END;
CREATE TRIGGER IF NOT EXISTS global_daily_update AFTER UPDATE ON counts BEGIN
INSERT INTO global_daily VALUES(new.day,new.mode,new.map,new.cycle,new.raids-old.raids,new.known_outcome-old.known_outcome,new.survived-old.survived,new.killed-old.killed,new.kills-old.kills,new.known_kills-old.known_kills) ON CONFLICT(day,mode,map,cycle) DO UPDATE SET raids=raids+excluded.raids,known_outcome=known_outcome+excluded.known_outcome,survived=survived+excluded.survived,killed=killed+excluded.killed,kills=kills+excluded.kills,known_kills=known_kills+excluded.known_kills;
DELETE FROM global_daily WHERE raids=0 AND day=new.day AND mode=new.mode AND map=new.map AND cycle=new.cycle; END;
CREATE TRIGGER IF NOT EXISTS global_daily_delete AFTER DELETE ON counts BEGIN
INSERT INTO global_daily VALUES(old.day,old.mode,old.map,old.cycle,-old.raids,-old.known_outcome,-old.survived,-old.killed,-old.kills,-old.known_kills) ON CONFLICT(day,mode,map,cycle) DO UPDATE SET raids=raids+excluded.raids,known_outcome=known_outcome+excluded.known_outcome,survived=survived+excluded.survived,killed=killed+excluded.killed,kills=kills+excluded.kills,known_kills=known_kills+excluded.known_kills;
DELETE FROM global_daily WHERE raids=0 AND day=old.day AND mode=old.mode AND map=old.map AND cycle=old.cycle; END;

";
#[derive(Clone)]
struct App {
    db: PathBuf,
    config: crate::config::Config,
    reserve: u64,
    pilot: bool,
    gate: Arc<Semaphore>,
    admission: Arc<Semaphore>,
    limits: Arc<Mutex<Limits>>,
}
struct Limits {
    start: Instant,
    total: u32,
    registrations: u32,
    sources: HashMap<String, u32>,
    clients: HashMap<[u8; 16], u32>,
}
impl Limits {
    fn new() -> Self {
        Self {
            start: Instant::now(),
            total: 0,
            registrations: 0,
            sources: HashMap::new(),
            clients: HashMap::new(),
        }
    }
}
type ErrCode = StatusCode;
type R<T> = Result<T, ErrCode>;
fn unavailable<T>(_: T) -> ErrCode {
    StatusCode::SERVICE_UNAVAILABLE
}
fn invalid<T>(_: T) -> ErrCode {
    StatusCode::BAD_REQUEST
}
fn hex<const N: usize>(s: &str) -> Option<[u8; N]> {
    if s.len() != N * 2
        || !s
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return None;
    }
    let mut out = [0; N];
    for (i, b) in out.iter_mut().enumerate() {
        *b = u8::from_str_radix(&s[i * 2..i * 2 + 2], 16).ok()?;
    }
    Some(out)
}
#[derive(Clone, Copy)]
struct Credential {
    id: [u8; 16],
    hash: [u8; 32],
}
fn credential(h: &HeaderMap) -> R<Credential> {
    if h.get_all("authorization").iter().count() != 1 {
        return Err(StatusCode::UNAUTHORIZED);
    }
    let value = h
        .get("authorization")
        .and_then(|h| h.to_str().ok())
        .and_then(|s| s.strip_prefix("Bearer "))
        .ok_or(StatusCode::UNAUTHORIZED)?;
    let (id, secret) = value.split_once('.').ok_or(StatusCode::UNAUTHORIZED)?;
    let id = hex(id).ok_or(StatusCode::UNAUTHORIZED)?;
    let secret = hex::<32>(secret).ok_or(StatusCode::UNAUTHORIZED)?;
    Ok(Credential {
        id,
        hash: Sha256::digest(secret).into(),
    })
}
fn allow(a: &App, c: Credential, registration_source: Option<String>) -> R<()> {
    let mut l = a.limits.lock().map_err(unavailable)?;
    if l.start.elapsed() >= Duration::from_secs(60) {
        *l = Limits::new();
    }
    if l.total >= 30_000 || l.clients.get(&c.id).copied().unwrap_or(0) >= 120 {
        return Err(StatusCode::TOO_MANY_REQUESTS);
    }
    if let Some(source) = registration_source {
        if l.registrations >= 600 || l.sources.get(&source).copied().unwrap_or(0) >= 8 {
            return Err(StatusCode::TOO_MANY_REQUESTS);
        }
        *l.sources.entry(source).or_default() += 1;
        l.registrations += 1;
    }
    l.total += 1;
    *l.clients.entry(c.id).or_default() += 1;
    Ok(())
}

// Cover JSON extraction as well as work waiting for SQLite.
async fn admit(
    State((a, trusted)): State<(App, Arc<String>)>,
    mut req: axum::extract::Request,
    next: axum::middleware::Next,
) -> Response {
    let c = match credential(req.headers()) {
        Ok(c) => c,
        Err(e) => return e.into_response(),
    };
    let source = req
        .uri()
        .path()
        .ends_with("/register")
        .then(|| crate::auth_entry::app_auth::source(req.headers(), &trusted));
    if let Err(e) = allow(&a, c, source) {
        return (e, [("retry-after", "60")]).into_response();
    }
    let Ok(_slot) = a.admission.try_acquire_owned() else {
        return (StatusCode::SERVICE_UNAVAILABLE, [("retry-after", "2")]).into_response();
    };
    // Bound the body read only. A timeout must not cancel an in-flight commit.
    if req.method() == axum::http::Method::POST {
        let body = std::mem::take(req.body_mut());
        let bytes = match tokio::time::timeout(
            Duration::from_secs(25),
            axum::body::to_bytes(body, MAX_BODY),
        )
        .await
        {
            Ok(Ok(bytes)) => bytes,
            Ok(Err(e))
                if std::error::Error::source(&e)
                    .is_some_and(|err| err.is::<http_body_util::LengthLimitError>()) =>
            {
                return StatusCode::PAYLOAD_TOO_LARGE.into_response();
            }
            _ => return StatusCode::REQUEST_TIMEOUT.into_response(),
        };
        *req.body_mut() = axum::body::Body::from(bytes);
    }
    req.extensions_mut().insert(c);
    next.run(req).await
}
#[cfg(unix)]
fn free_space(p: &Path) -> std::io::Result<u64> {
    use std::os::unix::ffi::OsStrExt;
    let p = std::ffi::CString::new(p.as_os_str().as_bytes())?;
    let mut v = std::mem::MaybeUninit::<libc::statvfs>::uninit();
    if unsafe { libc::statvfs(p.as_ptr(), v.as_mut_ptr()) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    let v = unsafe { v.assume_init() };
    let bytes = u128::from(v.f_bavail).saturating_mul(u128::from(v.f_frsize));
    Ok(u64::try_from(bytes).unwrap_or(u64::MAX))
}
#[cfg(windows)]
fn free_space(p: &Path) -> std::io::Result<u64> {
    use std::os::windows::ffi::OsStrExt;
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetDiskFreeSpaceExW(
            name: *const u16,
            available: *mut u64,
            total: *mut u64,
            free: *mut u64,
        ) -> i32;
    }
    let p: Vec<u16> = p.as_os_str().encode_wide().chain([0]).collect();
    let mut avail = 0;
    if unsafe {
        GetDiskFreeSpaceExW(
            p.as_ptr(),
            &mut avail,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    } == 0
    {
        return Err(std::io::Error::last_os_error());
    }
    Ok(avail)
}
const PILOT_MAX_BYTES: i64 = 512 * 1024 * 1024;
fn pilot_limit(db: &Connection, bytes: i64) -> R<()> {
    let size: i64 = db
        .pragma_query_value(None, "page_size", |r| r.get(0))
        .map_err(unavailable)?;
    let limit = bytes
        .checked_div(size)
        .filter(|n| *n > 0)
        .ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
    let actual: i64 = db
        .query_row(&format!("PRAGMA max_page_count={limit}"), [], |r| r.get(0))
        .map_err(unavailable)?;
    if actual != limit {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    Ok(())
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct VerifiedReceipt {
    format: u32,
    store_id: String,
    started: u64,
    verified: u64,
    bytes: u64,
    archive_bytes: u64,
    sha256: String,
    archive_sha256: String,
    totals: VerifiedTotals,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct VerifiedTotals {
    installations: u64,
    raids: u64,
    daily_facts: u64,
}
fn verify_pc_receipt(path: &Path, now: u64) -> R<[u8; 16]> {
    use std::io::Read;
    const MAX_RECEIPT: u64 = 4096;
    let bad = StatusCode::SERVICE_UNAVAILABLE;
    let meta = std::fs::symlink_metadata(path).map_err(unavailable)?;
    if !meta.is_file() || meta.len() == 0 || meta.len() > MAX_RECEIPT {
        return Err(bad);
    }
    let mut opts = std::fs::OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NOFOLLOW);
    }
    let mut bytes = Vec::new();
    opts.open(path)
        .map_err(unavailable)?
        .take(MAX_RECEIPT + 1)
        .read_to_end(&mut bytes)
        .map_err(unavailable)?;
    if bytes.len() as u64 > MAX_RECEIPT {
        return Err(bad);
    }
    let receipt: VerifiedReceipt = serde_json::from_slice(&bytes).map_err(unavailable)?;
    if receipt.format != 2
        || receipt.started == 0
        || receipt.started > receipt.verified
        || receipt.verified > now
        || now - receipt.started > 48 * 3600
        || !(1..=PILOT_MAX_BYTES as u64).contains(&receipt.bytes)
        || !(1..=520 * 1024 * 1024).contains(&receipt.archive_bytes)
        || hex::<32>(&receipt.sha256).is_none()
        || hex::<32>(&receipt.archive_sha256).is_none()
        || receipt.totals.daily_facts > receipt.totals.raids
        || (receipt.totals.raids > 0 && receipt.totals.installations == 0)
    {
        return Err(bad);
    }
    hex::<16>(&receipt.store_id).ok_or(bad)
}
fn store_identity(db: &Connection) -> R<[u8; 16]> {
    db.query_row("SELECT id FROM store_identity WHERE slot=1", [], |row| {
        row.get(0)
    })
    .map_err(unavailable)
}
fn disk(a: &App) -> R<()> {
    if a.pilot {
        let receipt = a.db.with_file_name("pc-verified");
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_err(unavailable)?
            .as_secs();
        let backed_up = verify_pc_receipt(&receipt, now)?;
        let db = Connection::open_with_flags(
            &a.db,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )
        .map_err(unavailable)?;
        if store_identity(&db)? != backed_up {
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
        let mut wal = a.db.as_os_str().to_os_string();
        wal.push("-wal");
        match std::fs::metadata(wal) {
            Ok(m) if m.len() < 128 * 1024 * 1024 => (),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
            _ => return Err(StatusCode::SERVICE_UNAVAILABLE),
        }
    }
    let free =
        free_space(a.db.parent().ok_or(StatusCode::SERVICE_UNAVAILABLE)?).map_err(unavailable)?;
    if free < a.reserve.saturating_add(32 * 1024 * 1024) {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    Ok(())
}
// Provisioning is explicit. Never silently replace a lost database on the root disk.
fn create_db(path: &Path) -> R<()> {
    if !path.is_absolute() || path.file_name().is_none() {
        return Err(StatusCode::BAD_REQUEST);
    }
    for suffix in ["-wal", "-shm", "-journal"] {
        let mut sidecar = path.as_os_str().to_os_string();
        sidecar.push(suffix);
        match std::fs::symlink_metadata(sidecar) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
            _ => return Err(StatusCode::BAD_REQUEST),
        }
    }
    let mut opts = std::fs::OpenOptions::new();
    opts.create_new(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    drop(opts.open(path).map_err(unavailable)?);
    let mut db = Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE)
        .map_err(unavailable)?;
    let t = db.transaction().map_err(unavailable)?;
    t.execute_batch(SCHEMA).map_err(unavailable)?;
    t.pragma_update(None, "user_version", 2)
        .map_err(unavailable)?;
    t.pragma_update(None, "application_id", DB_ID)
        .map_err(unavailable)?;
    t.commit().map_err(unavailable)
}
pub(crate) fn initialize() -> i32 {
    let args: Vec<_> = std::env::args_os().skip(2).collect();
    if args.len() != 1 {
        eprintln!("init-app-telemetry-db ABSOLUTE_NEW_DB");
        return 2;
    }
    match create_db(Path::new(&args[0])) {
        Ok(()) => {
            println!("APP_TELEMETRY_DB_INITIALIZED");
            0
        }
        Err(_) => {
            eprintln!("APP_TELEMETRY_INIT_FAILED check directory, free space and existing files");
            1
        }
    }
}
fn open(a: &App) -> R<Connection> {
    let mut db = Connection::open_with_flags(
        &a.db,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE | rusqlite::OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )
    .map_err(unavailable)?;
    db.busy_timeout(Duration::from_millis(500))
        .map_err(unavailable)?;
    let id: i64 = db
        .pragma_query_value(None, "application_id", |r| r.get(0))
        .map_err(unavailable)?;
    if id != DB_ID {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    if a.pilot {
        pilot_limit(&db, PILOT_MAX_BYTES)?;
    }
    db.pragma_update(None, "secure_delete", "ON")
        .map_err(unavailable)?;
    daily::migrate(&mut db)?;
    store_identity(&db)?;
    db.pragma_update(None, "journal_mode", "WAL")
        .map_err(unavailable)?;
    db.pragma_update(None, "synchronous", "FULL")
        .map_err(unavailable)?;
    db.pragma_update(None, "foreign_keys", "ON")
        .map_err(unavailable)?;
    Ok(db)
}
#[allow(deprecated)] // ring 0.17 pinned constant-time digest equality
fn verify_status(db: &Connection, c: Credential, allow_revoked: bool) -> R<()> {
    let found: Option<(Vec<u8>, i64)> = db
        .query_row(
            "SELECT hash,revoked FROM installations WHERE id=?1",
            [c.id.as_slice()],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
        .map_err(unavailable)?;
    if let Some((hash, revoked)) = found
        && hash.len() == 32
        && ring::constant_time::verify_slices_are_equal(&c.hash, &hash).is_ok()
        && (revoked == 0 || (allow_revoked && matches!(revoked, 1 | 2)))
    {
        return Ok(());
    }
    Err(StatusCode::UNAUTHORIZED)
}
fn verify(db: &Connection, c: Credential) -> R<()> {
    verify_status(db, c, false)
}
async fn job<F>(a: App, c: Credential, write: bool, f: F) -> Response
where
    F: FnOnce(&App, &mut Connection, Credential) -> R<Response> + Send + 'static,
{
    let Ok(Ok(permit)) =
        tokio::time::timeout(Duration::from_secs(2), a.gate.clone().acquire_owned()).await
    else {
        return (StatusCode::SERVICE_UNAVAILABLE, [("retry-after", "2")]).into_response();
    };
    let result = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        if write || !a.db.exists() {
            disk(&a)?;
        }
        let mut db = open(&a)?;
        f(&a, &mut db, c)
    })
    .await;
    let mut response = match result {
        Ok(Ok(r)) => r,
        Ok(Err(e)) if e == StatusCode::TOO_MANY_REQUESTS => (
            e,
            [(
                "retry-after",
                ((DAY - crate::now_ms().rem_euclid(DAY)) / 1000 + 1).to_string(),
            )],
        )
            .into_response(),
        Ok(Err(e)) => e.into_response(),
        Err(_) => StatusCode::SERVICE_UNAVAILABLE.into_response(),
    };
    response.headers_mut().insert(
        axum::http::header::CACHE_CONTROL,
        axum::http::HeaderValue::from_static("no-store"),
    );
    response
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Version {
    version: u32,
}
fn register_installation(db: &mut Connection, c: Credential, now: i64) -> R<()> {
    let tx = db.transaction().map_err(unavailable)?;
    let exists: bool = tx
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM installations WHERE id=?1)",
            [c.id.as_slice()],
            |r| r.get(0),
        )
        .map_err(unavailable)?;
    if exists {
        verify(&tx, c)?;
        return Ok(());
    }
    let day = now.div_euclid(DAY);
    let registered: i64 = tx
        .query_row(
            "SELECT coalesce((SELECT registrations FROM registration_daily WHERE day=?1),0)",
            [day],
            |r| r.get(0),
        )
        .map_err(unavailable)?;
    if registered >= 20_000 {
        return Err(StatusCode::TOO_MANY_REQUESTS);
    }
    tx.execute(
        "INSERT INTO installations(id,hash) VALUES(?1,?2)",
        params![c.id.as_slice(), c.hash.as_slice()],
    )
    .map_err(unavailable)?;
    tx.execute("INSERT INTO registration_daily VALUES(?1,1) ON CONFLICT(day) DO UPDATE SET registrations=registrations+1",[day]).map_err(unavailable)?;
    tx.commit().map_err(unavailable)
}
async fn register(
    State(a): State<App>,
    Extension(c): Extension<Credential>,
    Json(v): Json<Version>,
) -> Response {
    if v.version != 2 {
        return StatusCode::BAD_REQUEST.into_response();
    }
    job(a, c, true, |_, db, c| {
        register_installation(db, c, crate::now_ms())?;
        Ok(StatusCode::NO_CONTENT.into_response())
    })
    .await
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Batch {
    version: u32,
    raids: Vec<Raid>,
}
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Raid {
    id: String,
    revision: u64,
    map: String,
    mode: Option<String>,
    started_at: i64,
    ended_at: Option<i64>,
    estimated_end: Option<i64>,
    #[serde(default)]
    reconnects: u32,
    #[serde(default)]
    fast_reconnects: u32,
    outcome: Option<String>,
    role: Option<String>,
    screen_seconds: Option<u32>,
    preparation: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    in_party: Option<bool>,
    stats: Option<Stats>,
    #[serde(skip_serializing_if = "Option::is_none")]
    quality: Option<Quality>,
}
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Quality {
    schema: u8,
    app: [u16; 3],
    // 0 unknown, 1 outcome screen, 2 combat screen, 3 log, 4 network estimate.
    duration_source: u8,
    duration_seconds: Option<u32>,
    capture: Option<Capture>,
}
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Capture {
    ocr: u16,
    // Outcome, kills, combat, XP. 0 unseen, 1 identified, 2 partial, 3 core fields present.
    pages: [u8; 4],
    unclassified: u16,
    dropped: u16,
    rows: u16,
    expected: Option<u16>,
}
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Stats {
    kills: Option<u32>,
    shots: Option<u32>,
    hits: Option<u32>,
    damage: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    armor_damage: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    fatal_hits: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    accuracy_bp: Option<u32>,
    meters: Option<u32>,
    seconds: Option<u32>,
    xp: Option<u32>,
    // Omit absent levels so retries keep their pre-extension fingerprint.
    #[serde(skip_serializing_if = "Option::is_none")]
    pmc_level: Option<u8>,
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    xp_parts: std::collections::BTreeMap<String, u32>,
    headshots: Option<u32>,
    health_centi: Option<u32>,
    fractures: Option<u32>,
    bodies: Option<u32>,
    safes: Option<u32>,
    weapons: Option<u32>,
    mods: Option<u32>,
    gear: Option<u32>,
    fatal_hit: Option<String>,
    victims: Vec<Victim>,
    details: Vec<Detail>,
}
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Victim {
    faction: String,
    count: u32,
}
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Detail {
    index: u32,
    weapon: Option<String>,
    elapsed: Option<u32>,
    hit: Option<String>,
    distance_dm: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    faction: Option<String>,
}
fn pos(list: &[&str], v: &str) -> Option<i64> {
    list.iter().position(|x| *x == v).map(|p| p as i64 + 1)
}
fn permitted(v: &Option<String>, list: &[&str]) -> bool {
    v.as_deref().is_none_or(|v| list.contains(&v))
}
fn weapons(v: &str) -> bool {
    include_str!("telemetry_weapons_v1.txt")
        .lines()
        .any(|code| code == v)
}
// Storage format 1: positional numeric/null arrays with static ordinal codes,
// zlib compressed. Keys and indexed dimensions live in the enclosing row.
fn compact(r: &Raid) -> Vec<u8> {
    let stats = r.stats.as_ref().map(|s| {
        json!([
            s.kills,
            s.shots,
            s.hits,
            s.damage,
            s.meters,
            s.seconds,
            s.xp,
            s.headshots,
            s.health_centi,
            s.fractures,
            s.bodies,
            s.safes,
            s.weapons,
            s.mods,
            s.gear,
            s.fatal_hit.as_deref().and_then(|v| pos(ZONES, v)),
            s.victims
                .iter()
                .map(|v| json!([pos(FACTIONS, &v.faction), v.count]))
                .collect::<Vec<_>>(),
            s.details
                .iter()
                .map(|d| json!([
                    d.index,
                    d.weapon
                        .as_deref()
                        .and_then(|w| include_str!("telemetry_weapons_v1.txt")
                            .lines()
                            .position(|v| v == w))
                        .map(|p| p + 1),
                    d.elapsed,
                    d.hit.as_deref().and_then(|v| pos(ZONES, v)),
                    d.distance_dm,
                    d.faction.as_deref().and_then(|v| pos(FACTIONS, v))
                ]))
                .collect::<Vec<_>>(),
            s.pmc_level,
            s.xp_parts
                .iter()
                .map(|(key, value)| json!([pos(XP_FIELDS, key), value]))
                .collect::<Vec<_>>(),
            s.armor_damage,
            s.fatal_hits,
            s.accuracy_bp
        ])
    });
    json!([
        1,
        r.started_at,
        r.ended_at,
        r.estimated_end,
        r.reconnects,
        r.fast_reconnects,
        r.outcome.as_deref().and_then(|v| pos(OUTCOMES, v)),
        r.role.as_deref().and_then(|v| pos(ROLES, v)),
        r.screen_seconds,
        r.preparation,
        stats,
        r.in_party,
        r.quality.as_ref().map(|q| json!([
            q.schema,
            q.app,
            q.duration_source,
            q.duration_seconds,
            q.capture.as_ref().map(|c| json!([
                c.ocr,
                c.pages,
                c.unclassified,
                c.dropped,
                c.rows,
                c.expected
            ]))
        ]))
    ])
    .to_string()
    .into_bytes()
}
// Reader for archived storage format 1. Never silently interpret unknown layouts.
#[allow(dead_code)]
fn decode_fact(id: [u8; 32], revision: u64, map: usize, mode: usize, compressed: &[u8]) -> R<Raid> {
    use std::io::Read;
    let mut raw = Vec::new();
    flate2::read::ZlibDecoder::new(compressed)
        .take(MAX_BODY as u64 + 1)
        .read_to_end(&mut raw)
        .map_err(invalid)?;
    if raw.len() > MAX_BODY {
        return Err(StatusCode::BAD_REQUEST);
    }
    let v: serde_json::Value = serde_json::from_slice(&raw).map_err(invalid)?;
    let v = v
        .as_array()
        .filter(|v| matches!(v.len(), 11..=13) && v[0] == 1)
        .ok_or(StatusCode::BAD_REQUEST)?;
    fn label(v: &serde_json::Value, codes: &[&str]) -> R<serde_json::Value> {
        if v.is_null() {
            return Ok(serde_json::Value::Null);
        }
        let i = v
            .as_u64()
            .and_then(|i| i.checked_sub(1))
            .and_then(|i| usize::try_from(i).ok())
            .ok_or(StatusCode::BAD_REQUEST)?;
        Ok(json!(codes.get(i).ok_or(StatusCode::BAD_REQUEST)?))
    }
    let stats = if v[10].is_null() {
        serde_json::Value::Null
    } else {
        let st = v[10]
            .as_array()
            .filter(|v| matches!(v.len(), 18..=20 | 23))
            .ok_or(StatusCode::BAD_REQUEST)?;
        let mut obj = serde_json::Map::new();
        for (i, key) in [
            "kills",
            "shots",
            "hits",
            "damage",
            "meters",
            "seconds",
            "xp",
            "headshots",
            "health_centi",
            "fractures",
            "bodies",
            "safes",
            "weapons",
            "mods",
            "gear",
        ]
        .into_iter()
        .enumerate()
        {
            obj.insert(key.into(), st[i].clone());
        }
        // Original v2 records ended at details. Missing levels stay unknown.
        obj.insert("pmc_level".into(), st.get(18).cloned().unwrap_or_default());
        if let Some(parts) = st.get(19) {
            let mut fields = serde_json::Map::new();
            for entry in parts.as_array().ok_or(StatusCode::BAD_REQUEST)? {
                let pair = entry
                    .as_array()
                    .filter(|v| v.len() == 2)
                    .ok_or(StatusCode::BAD_REQUEST)?;
                let key = label(&pair[0], XP_FIELDS)?;
                let key = key.as_str().ok_or(StatusCode::BAD_REQUEST)?;
                if fields.insert(key.into(), pair[1].clone()).is_some() {
                    return Err(StatusCode::BAD_REQUEST);
                }
            }
            obj.insert("xp_parts".into(), serde_json::Value::Object(fields));
        }
        if st.len() == 23 {
            for (key, value) in ["armor_damage", "fatal_hits", "accuracy_bp"]
                .into_iter()
                .zip(&st[20..])
            {
                obj.insert(key.to_owned(), value.clone());
            }
        }
        obj.insert("fatal_hit".into(), label(&st[15], ZONES)?);
        let mut victims = Vec::new();
        for x in st[16].as_array().ok_or(StatusCode::BAD_REQUEST)? {
            let x = x
                .as_array()
                .filter(|v| v.len() == 2)
                .ok_or(StatusCode::BAD_REQUEST)?;
            victims.push(json!({"faction":label(&x[0],FACTIONS)?,"count":x[1]}))
        }
        let weapon_codes: Vec<_> = include_str!("telemetry_weapons_v1.txt").lines().collect();
        let mut details = Vec::new();
        for x in st[17].as_array().ok_or(StatusCode::BAD_REQUEST)? {
            let x = x
                .as_array()
                .filter(|v| matches!(v.len(), 5 | 6))
                .ok_or(StatusCode::BAD_REQUEST)?;
            details.push(json!({"index":x[0],"weapon":label(&x[1],&weapon_codes)?,"elapsed":x[2],"hit":label(&x[3],ZONES)?,"distance_dm":x[4],"faction":x.get(5).map(|v|label(v,FACTIONS)).transpose()?}))
        }
        obj.insert("victims".into(), json!(victims));
        obj.insert("details".into(), json!(details));
        serde_json::Value::Object(obj)
    };
    let quality = match v.get(12) {
        None | Some(serde_json::Value::Null) => None,
        Some(q) => {
            let q = q
                .as_array()
                .filter(|a| a.len() == 5)
                .ok_or(StatusCode::BAD_REQUEST)?;
            let capture = if q[4].is_null() {
                None
            } else {
                let c = q[4]
                    .as_array()
                    .filter(|a| a.len() == 6)
                    .ok_or(StatusCode::BAD_REQUEST)?;
                Some(
                    json!({"ocr":c[0],"pages":c[1],"unclassified":c[2],"dropped":c[3],"rows":c[4],"expected":c[5]}),
                )
            };
            Some(
                json!({"schema":q[0],"app":q[1],"duration_source":q[2],"duration_seconds":q[3],"capture":capture}),
            )
        }
    };
    let id = id
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<Vec<_>>()
        .join("");
    serde_json::from_value(json!({"id":id,"revision":revision,"map":MAPS.get(map.wrapping_sub(1)).ok_or(StatusCode::BAD_REQUEST)?,
         "mode":if mode==0{None}else{Some(*MODES.get(mode-1).ok_or(StatusCode::BAD_REQUEST)?)},
         "started_at":v[1],"ended_at":v[2],"estimated_end":v[3],"reconnects":v[4],"fast_reconnects":v[5],
         "outcome":label(&v[6],OUTCOMES)?,"role":label(&v[7],ROLES)?,"screen_seconds":v[8],"preparation":v[9],"stats":stats,"in_party":v.get(11),"quality":quality})).map_err(invalid)
}
fn validate(r: &Raid, now: i64) -> R<([u8; 32], i64, i64)> {
    let id = hex(&r.id).ok_or(StatusCode::BAD_REQUEST)?;
    let map = pos(MAPS, &r.map).ok_or(StatusCode::BAD_REQUEST)?;
    let mode = r
        .mode
        .as_deref()
        .map(|m| pos(MODES, m))
        .unwrap_or(Some(0))
        .ok_or(StatusCode::BAD_REQUEST)?;
    if let Some(q) = &r.quality
        && (q.schema != 1
            || q.duration_source > 4
            || (q.duration_source == 0) != q.duration_seconds.is_none()
            || q.duration_seconds.is_some_and(|n| n > 86400)
            || q.capture.as_ref().is_some_and(|c| {
                c.ocr == 0
                    || c.pages.iter().any(|&v| v > 3)
                    || c.rows > 100
                    || c.expected.is_some_and(|n| n > 1000)
                    || c.rows as usize != r.stats.as_ref().map_or(0, |s| s.details.len())
            }))
    {
        return Err(StatusCode::BAD_REQUEST);
    }
    if r.revision == 0
        || r.revision > i64::MAX as u64
        || r.started_at < 1_450_000_000_000
        || r.started_at > now.saturating_add(5 * 60_000)
        || [r.ended_at, r.estimated_end]
            .into_iter()
            .flatten()
            .any(|e| {
                e < r.started_at
                    || e > r.started_at.saturating_add(DAY)
                    || e > now.saturating_add(5 * 60_000)
            })
        || r.reconnects > 100
        || r.fast_reconnects > 100
        || r.screen_seconds.is_some_and(|x| x > 86400)
        || r.preparation.is_some_and(|x| x > 86400)
        || !permitted(&r.outcome, OUTCOMES)
        || !permitted(&r.role, ROLES)
    {
        return Err(StatusCode::BAD_REQUEST);
    }
    if let Some(s) = &r.stats {
        let mut factions = HashSet::new();
        let mut indexes = HashSet::new();
        if s.pmc_level
            .is_some_and(|level| !(1..=99).contains(&level) || r.role.as_deref() != Some("pmc"))
            || s.accuracy_bp.is_some_and(|v| v > 10000)
            || s.fatal_hits.is_some_and(|v| v > 1000)
            || s.armor_damage.is_some_and(|v| v > 100000)
            || s.xp_parts.iter().any(|(key, value)| {
                !XP_FIELDS.contains(&key.as_str())
                    || *value > if key == "bonus_pct" { 1000 } else { 999999 }
            })
            || s.victims.len() > FACTIONS.len()
            || s.details.len() > 100
            || !permitted(&s.fatal_hit, ZONES)
            || s.victims.iter().any(|v| {
                !FACTIONS.contains(&v.faction.as_str())
                    || v.count > 100
                    || !factions.insert(&v.faction)
            })
            || s.details.iter().any(|d| {
                d.index < 1
                    || d.index > 100
                    || !indexes.insert(d.index)
                    || d.weapon.as_deref().is_some_and(|w| !weapons(w))
                    || !permitted(&d.faction, FACTIONS)
                    || !permitted(&d.hit, ZONES)
                    || d.elapsed.is_some_and(|n| n > 86400)
                    || d.distance_dm.is_some_and(|n| n > 100_000)
            })
            || [s.kills, s.headshots]
                .into_iter()
                .flatten()
                .any(|x| x > 1000)
            || [
                s.shots,
                s.hits,
                s.damage,
                s.meters,
                s.seconds,
                s.xp,
                s.health_centi,
                s.fractures,
                s.bodies,
                s.safes,
                s.weapons,
                s.mods,
                s.gear,
            ]
            .into_iter()
            .flatten()
            .any(|n| n > 10_000_000)
        {
            return Err(StatusCode::BAD_REQUEST);
        }
    }
    Ok((id, map, mode))
}
fn cycle(a: &App, mode: i64, time: i64, now: i64) -> String {
    if mode != 3 {
        return String::new();
    }
    a.config
        .public_seasons(now)
        .into_iter()
        .find(|s| s.starts_at <= time && s.ends_at.is_none_or(|e| time < e))
        .map(|s| s.cycle_id)
        .unwrap_or_default()
}
#[derive(Clone, Copy, Default)]
struct Counts {
    day: i64,
    map: i64,
    mode: i64,
    known: i64,
    survived: i64,
    killed: i64,
    kills: i64,
    known_kills: i64,
}
fn adjust(db: &Connection, install: &[u8], cy: &str, c: Counts, sign: i64) -> R<()> {
    db.execute("INSERT INTO counts VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11)
 ON CONFLICT(install,day,map,mode,cycle) DO UPDATE SET raids=raids+excluded.raids,known_outcome=known_outcome+excluded.known_outcome,survived=survived+excluded.survived,killed=killed+excluded.killed,kills=kills+excluded.kills,known_kills=known_kills+excluded.known_kills",
 params![install,c.day,c.map,c.mode,cy,sign,c.known*sign,c.survived*sign,c.killed*sign,c.kills*sign,c.known_kills*sign]).map_err(unavailable)?;
    if sign < 0 {
        db.execute("DELETE FROM counts WHERE install=?1 AND day=?2 AND map=?3 AND mode=?4 AND cycle=?5 AND raids=0",params![install,c.day,c.map,c.mode,cy]).map_err(unavailable)?;
    }
    Ok(())
}
// Keep the wire fingerprint for idempotent retries. Missing OCR values must
// stay unknown in both the compact archive and the derived statistics.
fn filter_ocr(r: &mut Raid) {
    let Some(s) = &mut r.stats else { return };
    s.kills = s
        .kills
        .filter(|&n| n <= 100 && s.details.iter().all(|d| d.index <= n));
    s.headshots = s
        .headshots
        .filter(|&n| n <= 100 && s.kills.is_none_or(|k| n <= k));
    s.shots = s.shots.filter(|&n| n < 10000);
    // One shot can have multiple hits.
    s.hits = s.hits.filter(|&n| n < 10000);
    s.damage = s.damage.filter(|&n| n <= 100000);
    s.meters = s.meters.filter(|&n| n <= 100000);
    s.seconds = s.seconds.filter(|&n| n <= 86400);
    s.xp = s.xp.filter(|&n| n <= 999999);
}

fn ingest(a: &App, db: &mut Connection, c: Credential, b: Batch, now: i64) -> R<()> {
    verify(db, c)?;
    if b.version != 2 || b.raids.is_empty() || b.raids.len() > 100 {
        return Err(StatusCode::BAD_REQUEST);
    }
    let mut seen = HashSet::new();
    let tx = db.transaction().map_err(unavailable)?;
    let day = now.div_euclid(DAY);
    let previous: i64 = tx
        .query_row(
            "SELECT coalesce((SELECT accepted FROM received_daily WHERE install=?1 AND day=?2),0)",
            params![c.id.as_slice(), day],
            |r| r.get(0),
        )
        .map_err(unavailable)?;
    let global: i64 = tx
        .query_row(
            "SELECT coalesce((SELECT accepted FROM received_global WHERE day=?1),0)",
            [day],
            |r| r.get(0),
        )
        .map_err(unavailable)?;
    let remaining = (5000 - previous).min(1_000_000 - global);
    let mut changed = 0i64;
    for mut r in b.raids {
        let (id, map, mode) = validate(&r, now)?;
        if !seen.insert(id) {
            return Err(StatusCode::BAD_REQUEST);
        }
        let packed = serde_json::to_vec(&r).map_err(invalid)?;
        let hash = Sha256::digest(&packed);
        let previous=tx.query_row("SELECT revision, fingerprint,day,map,mode,cycle,known_outcome,survived,killed,kills,known_kills FROM raids WHERE install=?1 AND id=?2",params![c.id.as_slice(),id.as_slice()],|row|Ok((row.get::<_,i64>(0)?,row.get::<_,Vec<u8>>(1)?,row.get::<_,String>(5)?,Counts{day:row.get(2)?,map:row.get(3)?,mode:row.get(4)?,known:row.get(6)?,survived:row.get(7)?,killed:row.get(8)?,kills:row.get(9)?,known_kills:row.get(10)?}))).optional().map_err(unavailable)?;
        if let Some((rev, fp, _, _)) = &previous {
            if *rev > r.revision as i64 {
                continue;
            }
            if *rev == r.revision as i64 {
                if fp.as_slice() != hash.as_slice() {
                    return Err(StatusCode::CONFLICT);
                }
                continue;
            }
        }
        if changed >= remaining {
            return Err(StatusCode::TOO_MANY_REQUESTS);
        }
        if let Some((_, _, cy, old)) = previous {
            tx.execute("DELETE FROM daily_facts WHERE day=?1 AND mode=?2 AND map=?3 AND install=?4 AND id=?5",params![old.day,old.mode,old.map,c.id.as_slice(),id.as_slice()]).map_err(unavailable)?;
            adjust(&tx, &c.id, &cy, old, -1)?;
        }
        filter_ocr(&mut r);
        use std::io::Write;
        let mut encoder = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::fast());
        encoder.write_all(&compact(&r)).map_err(unavailable)?;
        let data = encoder.finish().map_err(unavailable)?;
        let cy = cycle(a, mode, r.started_at, now);
        let kills = r.stats.as_ref().and_then(|s| s.kills);
        let counts = Counts {
            day: r.started_at.div_euclid(DAY),
            map,
            mode,
            known: i64::from(r.outcome.as_deref().is_some_and(|x| x != "unknown")),
            survived: i64::from(r.outcome.as_deref() == Some("survived")),
            killed: i64::from(r.outcome.as_deref() == Some("killed")),
            kills: kills.unwrap_or(0) as i64,
            known_kills: i64::from(kills.is_some()),
        };
        let individual: i64 = tx
            .query_row(
                "SELECT coalesce(sum(raids),0) FROM counts WHERE install=?1 AND day=?2",
                params![c.id.as_slice(), counts.day],
                |row| row.get(0),
            )
            .map_err(unavailable)?;
        if individual >= 512 {
            return Err(StatusCode::UNPROCESSABLE_ENTITY);
        }
        tx.execute(
            "INSERT OR REPLACE INTO raids VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14)",
            params![
                c.id.as_slice(),
                id.as_slice(),
                r.revision as i64,
                counts.day,
                map,
                mode,
                cy,
                counts.known,
                counts.survived,
                counts.killed,
                counts.kills,
                counts.known_kills,
                hash.as_slice(),
                data
            ],
        )
        .map_err(unavailable)?;
        daily::project(&tx, &c.id, &id, &cy, counts, &r)?;
        adjust(&tx, &c.id, &cy, counts, 1)?;
        changed += 1;
    }
    // Real receive-day budgets cannot be bypassed by claiming old raid dates.
    if changed > 0 {
        tx.execute("INSERT INTO received_daily VALUES(?1,?2,?3) ON CONFLICT(install,day) DO UPDATE SET accepted=accepted+excluded.accepted",params![c.id.as_slice(),day,changed]).map_err(unavailable)?;
        tx.execute("INSERT INTO received_global VALUES(?1,?2) ON CONFLICT(day) DO UPDATE SET accepted=accepted+excluded.accepted",params![day,changed]).map_err(unavailable)?;
    }
    tx.commit().map_err(unavailable)
}
async fn raids(
    State(a): State<App>,
    Extension(c): Extension<Credential>,
    Json(b): Json<Batch>,
) -> Response {
    job(a, c, true, move |a, db, c| {
        ingest(a, db, c, b, crate::now_ms())?;
        Ok(StatusCode::NO_CONTENT.into_response())
    })
    .await
}
// Withdrawal is authenticated even when an installation is blocked. Status 1
// is an operator credential block; status 2 is an explicit deleted-contribution
// tombstone. Retain the verification hash so a retry is safe and the old key
// cannot become active again. All fact and aggregate changes are atomic.
fn revoke_installation(db: &mut Connection, c: Credential) -> R<()> {
    db.pragma_update(None, "secure_delete", "ON")
        .map_err(unavailable)?;
    let tx = db.transaction().map_err(unavailable)?;
    verify_status(&tx, c, true)?;
    // Use the archive's install-first primary key and daily_facts' full key.
    // Never scan the whole archive for a single installation's deletion.
    tx.execute("DELETE FROM daily_facts WHERE (day,mode,map,install,id) IN (SELECT day,mode,map,install,id FROM raids WHERE install=?1)", [c.id.as_slice()]).map_err(unavailable)?;
    tx.execute("DELETE FROM counts WHERE install=?1", [c.id.as_slice()])
        .map_err(unavailable)?;
    tx.execute("DELETE FROM raids WHERE install=?1", [c.id.as_slice()])
        .map_err(unavailable)?;
    tx.execute(
        "DELETE FROM received_daily WHERE install=?1",
        [c.id.as_slice()],
    )
    .map_err(unavailable)?;
    // received_global is a non-identifying abuse-prevention counter; don't
    // refund global receive quotas when a contribution is removed.
    tx.execute(
        "UPDATE installations SET revoked=2 WHERE id=?1",
        [c.id.as_slice()],
    )
    .map_err(unavailable)?;
    tx.commit().map_err(unavailable)
}
async fn delete(
    State(a): State<App>,
    Extension(c): Extension<Credential>,
    Json(v): Json<Version>,
) -> Response {
    if v.version != 2 {
        return StatusCode::BAD_REQUEST.into_response();
    }
    job(a, c, false, |a, db, c| {
        verify_status(db, c, true)?;
        // Privacy withdrawal is independent of upload admission, including an
        // expired backup receipt or the ordinary 5 GiB site reserve. Keep the
        // emergency disk floor; report a retryable failure if it cannot commit.
        if free_space(a.db.parent().ok_or(StatusCode::SERVICE_UNAVAILABLE)?).map_err(unavailable)?
            < 32 * 1024 * 1024
        {
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
        revoke_installation(db, c)?;
        Ok(StatusCode::NO_CONTENT.into_response())
    })
    .await
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StatsQuery {
    mode: Option<String>,
    map: Option<String>,
    cycle: Option<String>,
}
#[derive(Serialize)]
struct Totals {
    raids: i64,
    known_outcome: i64,
    survived: i64,
    killed: i64,
    kills: i64,
    known_kills: i64,
}
fn stats_data(a: &App, db: &Connection, c: Credential, q: StatsQuery, now: i64) -> R<Response> {
    verify(db, c)?;
    let mode = q.mode.as_deref().unwrap_or("all");
    let mode = if mode == "all" {
        0
    } else {
        pos(MODES, mode).ok_or(StatusCode::BAD_REQUEST)?
    };
    let map = match q.map {
        Some(m) => pos(MAPS, &m).ok_or(StatusCode::BAD_REQUEST)?,
        None => 0,
    };
    let cy = q
        .cycle
        .or_else(|| {
            (mode == 3)
                .then(|| a.config.active_leaderboard_cycle(now).map(str::to_string))
                .flatten()
        })
        .unwrap_or_default();
    if !cy.is_empty() && (mode != 3 || a.config.cycle_starts_at(&cy).is_none()) {
        return Err(StatusCode::BAD_REQUEST);
    }
    let total = |own: bool| -> R<Totals> {
        db.query_row("SELECT coalesce(sum(raids),0),coalesce(sum(known_outcome),0),coalesce(sum(survived),0),coalesce(sum(killed),0),coalesce(sum(kills),0),coalesce(sum(known_kills),0) FROM scope_counts WHERE (?1=0 OR mode=?1) AND (?2=0 OR map=?2) AND (?3='' OR cycle=?3) AND ((?4=0 AND install<>?5) OR (?4=1 AND install=?5))",params![mode,map,cy,own,c.id.as_slice()],|r|Ok(Totals{raids:r.get(0)?,known_outcome:r.get(1)?,survived:r.get(2)?,killed:r.get(3)?,kills:r.get(4)?,known_kills:r.get(5)?})).map_err(unavailable)
    };
    let top = |day: i64| -> R<Vec<serde_json::Value>> {
        let mut s=db.prepare("SELECT map,sum(raids) AS n FROM counts WHERE day=?1 AND (?2=0 OR mode=?2) AND (?3='' OR cycle=?3) GROUP BY map HAVING count(DISTINCT install)>=5 ORDER BY n DESC,map LIMIT 3").map_err(unavailable)?;
        let rows = s
            .query_map(params![day, mode, cy], |r| {
                Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?))
            })
            .map_err(unavailable)?;
        rows.map(|r|{let(m,n)=r.map_err(unavailable)?;Ok(json!({"map":MAPS.get(usize::try_from(m).map_err(unavailable)?.wrapping_sub(1)).ok_or(StatusCode::SERVICE_UNAVAILABLE)?,"raids":n}))}).collect()
    };
    let own = total(true)?;
    let mut community = serde_json::to_value(total(false)?).map_err(unavailable)?;
    let (outcome_users,kill_users):(i64,i64)=db.query_row("SELECT count(DISTINCT CASE WHEN known_outcome>0 THEN install END),count(DISTINCT CASE WHEN known_kills>0 THEN install END) FROM scope_counts WHERE (?1=0 OR mode=?1) AND (?2=0 OR map=?2) AND (?3='' OR cycle=?3) AND install<>?4",params![mode,map,cy,c.id.as_slice()],|r|Ok((r.get(0)?,r.get(1)?))).map_err(unavailable)?;
    if outcome_users < 5 {
        for k in ["known_outcome", "survived", "killed"] {
            community[k] = json!(null);
        }
    }
    if kill_users < 5 {
        for k in ["known_kills", "kills"] {
            community[k] = json!(null);
        }
    }

    let (participants,higher):(i64,i64)=db.query_row("SELECT count(*),coalesce(sum(n>?4),0) FROM (SELECT sum(raids) AS n FROM scope_counts WHERE (?1=0 OR mode=?1) AND (?2=0 OR map=?2) AND (?3='' OR cycle=?3) GROUP BY install)",params![mode,map,cy,own.raids],|r|Ok((r.get(0)?,r.get(1)?))).map_err(unavailable)?;
    Ok(Json(json!({"version":2,"today":top(now.div_euclid(DAY))?,"yesterday":top(now.div_euclid(DAY)-1)?,"own":own,"community":(participants-i64::from(own.raids>0)>=5).then_some(community),"rank":{"position":(participants>=5&&own.raids>0).then_some(higher+1),"participants":(participants>=5).then_some(participants)}})).into_response())
}
async fn stats(
    State(a): State<App>,
    Extension(c): Extension<Credential>,
    Query(q): Query<StatsQuery>,
) -> Response {
    job(a, c, false, move |a, db, c| {
        stats_data(a, db, c, q, crate::now_ms())
    })
    .await
}
fn receiver_db(enabled: Option<&str>, path: Option<PathBuf>) -> Option<PathBuf> {
    if enabled != Some("1") {
        return None;
    }
    path.filter(|p| p.is_absolute() && p.file_name().is_some())
}
pub(crate) fn router(config: crate::config::Config) -> Router {
    configured_router(
        config,
        std::env::var("APP_TELEMETRY_ENABLED").ok().as_deref(),
        std::env::var_os("APP_TELEMETRY_DB").map(PathBuf::from),
    )
}
fn configured_router(
    config: crate::config::Config,
    enabled: Option<&str>,
    path: Option<PathBuf>,
) -> Router {
    let Some(db) = receiver_db(enabled, path) else {
        return Router::new();
    };
    let reserve = std::env::var("APP_TELEMETRY_RESERVE_BYTES")
        .ok()
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(5 * 1024 * 1024 * 1024)
        .max(5 * 1024 * 1024 * 1024);
    let a = App {
        db,
        config,
        reserve,
        pilot: std::env::var("APP_TELEMETRY_SHARED_DISK").as_deref() == Ok("1"),
        gate: Arc::new(Semaphore::new(1)),
        admission: Arc::new(Semaphore::new(32)),
        limits: Arc::new(Mutex::new(Limits::new())),
    };
    if std::env::var("APP_TELEMETRY_MONITOR").as_deref() == Ok("1") {
        runtime::monitored(a)
    } else {
        routes(a)
    }
}
fn routes(a: App) -> Router {
    Router::new()
        .route("/api/app/v2/register", post(register))
        .route("/api/app/v2/raids", post(raids))
        .route("/api/app/v2/delete", post(delete))
        .route("/api/app/v2/stats", get(stats))
        .route("/api/app/v2/daily", get(daily::daily))
        .layer(DefaultBodyLimit::max(MAX_BODY))
        .route_layer(axum::middleware::from_fn_with_state(
            (
                a.clone(),
                Arc::new(crate::config::trusted_ip_header(
                    std::env::var("TRUSTED_IP_HEADER").ok().as_deref(),
                )),
            ),
            admit,
        ))
        .with_state(a)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn setup() -> (App, Connection, Credential) {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(SCHEMA).unwrap();
        let a = App {
            db: PathBuf::new(),
            config: crate::config::Config::from_map(&HashMap::new()),
            reserve: 0,
            pilot: false,
            gate: Arc::new(Semaphore::new(1)),
            admission: Arc::new(Semaphore::new(32)),
            limits: Arc::new(Mutex::new(Limits::new())),
        };
        let c = Credential {
            id: [1; 16],
            hash: [2; 32],
        };
        db.execute(
            "INSERT INTO installations(id,hash) VALUES(?1,?2)",
            params![c.id.as_slice(), c.hash.as_slice()],
        )
        .unwrap();
        (a, db, c)
    }
    const NOW: i64 = 1_800_000_000_000;
    fn raid(id: u8, revision: u64, mode: Option<&str>, outcome: Option<&str>) -> Raid {
        Raid {
            id: format!("{id:02x}").repeat(32),
            revision,
            map: "customs".into(),
            mode: mode.map(str::to_string),
            started_at: NOW - 3600000,
            ended_at: None,
            estimated_end: None,
            reconnects: 0,
            fast_reconnects: 0,
            outcome: outcome.map(str::to_string),
            role: None,
            screen_seconds: None,
            preparation: None,
            in_party: None,
            quality: None,
            stats: None,
        }
    }
    fn batch(raids: Vec<Raid>) -> Batch {
        Batch { version: 2, raids }
    }
    fn counts(db: &Connection) -> (i64, i64, i64) {
        db.query_row("SELECT COALESCE(sum(raids),0),coalesce(sum(known_outcome),0),coalesce(sum(survived),0) FROM counts",[],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?))).unwrap()
    }
    #[test]
    fn duplicate_revision_and_repair_are_atomic() {
        let (a, mut db, c) = setup();
        ingest(&a, &mut db, c, batch(vec![raid(1, 1, None, None)]), NOW).unwrap();
        ingest(&a, &mut db, c, batch(vec![raid(1, 1, None, None)]), NOW).unwrap();
        assert_eq!(counts(&db), (1, 0, 0));
        assert_eq!(
            ingest(
                &a,
                &mut db,
                c,
                batch(vec![raid(2, 1, None, None), raid(1, 1, Some("pve"), None)]),
                NOW
            ),
            Err(StatusCode::CONFLICT)
        );
        assert_eq!(counts(&db), (1, 0, 0));
        ingest(
            &a,
            &mut db,
            c,
            batch(vec![raid(1, 2, Some("pve"), Some("survived"))]),
            NOW,
        )
        .unwrap();
        ingest(&a, &mut db, c, batch(vec![raid(1, 1, None, None)]), NOW).unwrap();
        assert_eq!(counts(&db), (1, 1, 1));
        let mode: i64 = db
            .query_row("SELECT mode FROM counts", [], |r| r.get(0))
            .unwrap();
        assert_eq!(mode, 2);
    }
    #[test]
    fn different_installations_isolated_and_revoked_token_rejected() {
        let (a, mut db, c) = setup();
        let c2 = Credential {
            id: [3; 16],
            hash: [4; 32],
        };
        db.execute(
            "INSERT INTO installations(id,hash) VALUES(?1,?2)",
            params![c2.id.as_slice(), c2.hash.as_slice()],
        )
        .unwrap();
        ingest(&a, &mut db, c, batch(vec![raid(1, 1, None, None)]), NOW).unwrap();
        ingest(&a, &mut db, c2, batch(vec![raid(1, 1, None, None)]), NOW).unwrap();
        assert_eq!(counts(&db), (2, 0, 0));
        let bad = Credential {
            id: c.id,
            hash: [5; 32],
        };
        assert_eq!(verify(&db, bad), Err(StatusCode::UNAUTHORIZED));
        db.execute(
            "UPDATE installations SET revoked=1 WHERE id=?1",
            [c.id.as_slice()],
        )
        .unwrap();
        assert_eq!(
            ingest(&a, &mut db, c, batch(vec![raid(2, 1, None, None)]), NOW),
            Err(StatusCode::UNAUTHORIZED)
        );
    }
    #[test]
    fn private_fields_and_invalid_maps_are_rejected() {
        let (a, mut db, c) = setup();
        let mut r = raid(1, 1, None, None);
        r.map = "some-name".into();
        assert_eq!(
            ingest(&a, &mut db, c, batch(vec![raid(2, 1, None, None), r]), NOW),
            Err(StatusCode::BAD_REQUEST)
        );
        assert_eq!(counts(&db), (0, 0, 0));
        let mut raw = serde_json::to_value(raid(1, 1, None, None)).unwrap();
        raw["victimName"] = json!("not permitted");
        assert!(serde_json::from_value::<Raid>(raw).is_err());
    }
    #[tokio::test]
    async fn overview_uses_unique_counts_private_rank_and_utc_day() {
        let (a, mut db, c) = setup();
        ingest(
            &a,
            &mut db,
            c,
            batch(vec![
                raid(1, 1, Some("pve"), Some("killed")),
                raid(2, 1, None, None),
            ]),
            NOW,
        )
        .unwrap();
        let r = stats_data(
            &a,
            &db,
            c,
            StatsQuery {
                mode: Some("pve".into()),
                map: None,
                cycle: None,
            },
            NOW,
        )
        .unwrap();
        let raw = axum::body::to_bytes(r.into_body(), 65536).await.unwrap();
        let v: serde_json::Value = serde_json::from_slice(&raw).unwrap();
        assert_eq!(v["own"]["raids"], 1);
        assert_eq!(v["own"]["known_outcome"], 1);
        assert!(v["rank"]["position"].is_null());
        assert_eq!(v["today"].as_array().unwrap().len(), 0);
        assert!(v["community"].is_null());
        assert!(!String::from_utf8_lossy(&raw).contains(&"01".repeat(16)));
    }
    #[test]
    fn desktop_quality_packet_roundtrip() {
        // Synthetic pending() payload from the desktop client's minimal packet test.
        let wire = r#"{"id":"0b8713a7762d2bfeafa62ef1f19e82e5b99d5ab5ca7b6495a2ae8ce63678aa2f","map":"customs","mode":null,"outcome":null,"quality":{"app":[0,5,0],"capture":{"dropped":1,"expected":3,"ocr":1,"pages":[3,2,1,0],"rows":1,"unclassified":2},"duration_seconds":123,"duration_source":1,"schema":1},"revision":1,"role":"pmc","started_at":1798521000000,"stats":{"damage":null,"details":[{"distance_dm":null,"faction":"GUARD","hit":null,"index":3,"weapon":"MOSIN SNIPER"}],"fatal_hit":null,"headshots":null,"hits":null,"kills":null,"meters":null,"pmc_level":22,"shots":null,"victims":[{"count":1,"faction":"GUARD"}],"xp":null,"xp_parts":{"combat":30}}}"#;
        let (a, mut db, c) = setup();
        for _ in 0..2 {
            let r: Raid = serde_json::from_str(wire).unwrap();
            ingest(&a, &mut db, c, batch(vec![r]), NOW).unwrap();
        }
        let (n, bytes): (i64, Vec<u8>) = db
            .query_row("SELECT count(*),data FROM raids", [], |row| {
                Ok((row.get(0)?, row.get(1)?))
            })
            .unwrap();
        assert_eq!(n, 1);
        let decoded = decode_fact([1; 32], 1, 2, 0, &bytes).unwrap();
        let q = decoded.quality.unwrap();
        assert_eq!(q.duration_seconds, Some(123));
        assert_eq!(q.capture.unwrap().pages, [3, 2, 1, 0]);
        let s = decoded.stats.unwrap();
        assert_eq!(s.pmc_level, Some(22));
        assert_eq!(s.details[0].faction.as_deref(), Some("GUARD"));
        assert_eq!(s.details[0].weapon.as_deref(), Some("MOSIN SNIPER"));
        assert_eq!(s.details[0].elapsed, None);
    }

    #[test]
    fn archive_roundtrip_preserves_structured_fields_and_unknown() {
        let (a, mut db, c) = setup();
        let mut record = raid(1, 1, Some("regular"), Some("killed"));
        record.in_party = Some(true);
        record.quality = Some(Quality {
            schema: 1,
            app: [0, 5, 0],
            duration_source: 2,
            duration_seconds: Some(30),
            capture: Some(Capture {
                ocr: 1,
                pages: [1, 3, 2, 0],
                unclassified: 1,
                dropped: 0,
                rows: 1,
                expected: Some(1),
            }),
        });
        record.role = Some("pmc".into());
        record.stats = Some(Stats {
            kills: Some(1),
            shots: Some(3),
            hits: Some(0),
            damage: None,
            armor_damage: Some(226),
            fatal_hits: Some(3),
            accuracy_bp: Some(900),
            meters: Some(42),
            seconds: Some(30),
            xp: Some(20),
            pmc_level: Some(52),
            xp_parts: [("combat".to_owned(), 2782), ("headshots".to_owned(), 962)]
                .into_iter()
                .collect(),
            headshots: Some(1),
            health_centi: Some(50),
            fractures: Some(0),
            bodies: Some(2),
            safes: None,
            weapons: Some(3),
            mods: Some(0),
            gear: Some(4),
            fatal_hit: Some("head_neck".into()),
            victims: vec![Victim {
                faction: "USEC".into(),
                count: 1,
            }],
            details: vec![Detail {
                index: 1,
                weapon: Some("AK-74M".into()),
                elapsed: Some(30),
                hit: None,
                distance_dm: Some(100),
                faction: Some("USEC".into()),
            }],
        });
        let expected = serde_json::to_value(&record).unwrap();
        use std::io::Write;
        let mut legacy: serde_json::Value = serde_json::from_slice(&compact(&record)).unwrap();
        legacy.as_array_mut().unwrap().pop();
        legacy[10][17][0].as_array_mut().unwrap().truncate(5);
        assert_eq!(legacy.as_array_mut().unwrap().pop(), Some(json!(true)));
        assert_eq!(legacy[10][22], 900);
        legacy[10].as_array_mut().unwrap().truncate(19);
        assert_eq!(legacy[10].as_array_mut().unwrap().pop(), Some(json!(52)));
        let mut encoder = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::fast());
        encoder.write_all(legacy.to_string().as_bytes()).unwrap();
        let old = decode_fact([1; 32], 1, 1, 1, &encoder.finish().unwrap())
            .unwrap()
            .stats
            .unwrap();
        assert_eq!((old.xp, old.pmc_level), (Some(20), None));
        assert!(old.details[0].faction.is_none());
        for (path, bad) in [
            ("/quality/capture/pages/0", json!(4)),
            ("/quality/capture/rows", json!(2)),
            ("/stats/details/0/faction", json!("private name")),
        ] {
            let mut invalid = expected.clone();
            *invalid.pointer_mut(path).unwrap() = bad;
            assert!(validate(&serde_json::from_value(invalid).unwrap(), NOW).is_err());
        }
        let mut input = expected.clone();
        for key in ["armor_damage", "fatal_hits", "accuracy_bp"] {
            input["stats"][key] = json!(100001);
            assert!(validate(&serde_json::from_value(input.clone()).unwrap(), NOW).is_err());
            input["stats"].as_object_mut().unwrap().remove(key);
        }
        input["stats"].as_object_mut().unwrap().remove("pmc_level");
        input["stats"]["xp_parts"]["nickname"] = json!(123);
        assert!(validate(&serde_json::from_value(input.clone()).unwrap(), NOW).is_err());
        input["stats"].as_object_mut().unwrap().remove("xp_parts");
        let previous: Raid = serde_json::from_value(input.clone()).unwrap();
        assert_eq!(serde_json::to_value(&previous).unwrap(), input);
        assert!(validate(&previous, NOW).is_ok());
        for level in [0, 100] {
            input["stats"]["pmc_level"] = json!(level);
            assert!(validate(&serde_json::from_value(input.clone()).unwrap(), NOW).is_err());
        }
        input["stats"]["pmc_level"] = json!(52);
        input["role"] = json!("scav");
        assert!(validate(&serde_json::from_value(input).unwrap(), NOW).is_err());
        ingest(&a, &mut db, c, batch(vec![record]), NOW).unwrap();
        let bytes: Vec<u8> = db
            .query_row("SELECT data FROM raids", [], |row| row.get(0))
            .unwrap();
        let decoded = decode_fact([1; 32], 1, 2, 1, &bytes).unwrap();
        assert_eq!(serde_json::to_value(decoded).unwrap(), expected);
    }
    #[tokio::test]
    async fn privacy_threshold_releases_at_five_distinct_installations() {
        let (a, mut db, c) = setup();
        for i in 1..=6u8 {
            let idc = Credential {
                id: [i; 16],
                hash: [2; 32],
            };
            db.execute(
                "INSERT OR IGNORE INTO installations(id,hash) VALUES(?1,?2)",
                params![idc.id.as_slice(), idc.hash.as_slice()],
            )
            .unwrap();
            ingest(
                &a,
                &mut db,
                idc,
                batch(vec![raid(1, 1, Some("pve"), Some("survived"))]),
                NOW,
            )
            .unwrap();
        }
        let r = stats_data(
            &a,
            &db,
            c,
            StatsQuery {
                mode: Some("pve".into()),
                map: None,
                cycle: None,
            },
            NOW,
        )
        .unwrap();
        let raw = axum::body::to_bytes(r.into_body(), 65536).await.unwrap();
        let v: serde_json::Value = serde_json::from_slice(&raw).unwrap();
        assert_eq!(v["community"]["raids"], 5);
        assert!(v["community"]["kills"].is_null());
        assert_eq!(v["rank"]["position"], 1);
        assert_eq!(v["today"][0]["raids"], 6);
    }
    #[test]
    fn daily_excludes_self_and_tracks_revisions_and_sparse_fields() {
        let (a, mut db, c) = setup();
        let data = |i: u8, rev: u64| {
            let mut r = raid(1, rev, Some("pve"), Some("survived"));
            r.role = Some("pmc".into());
            r.in_party = Some(true);
            r.stats = Some(
                serde_json::from_value(
                    json!({"kills":1,"shots":10,"hits":3,"xp":if rev==2{100}else{10*(i-2)},
                "pmc_level":25,"damage":(i!=6).then_some(120),
                "victims":[],"details":[{"index":1,"weapon":"M4A1","hit":"head"}]}),
                )
                .unwrap(),
            );
            r
        };
        let report = |db: &Connection, role: &str| {
            let q = serde_json::from_value(
                json!({"day":(NOW-3600000)/DAY,"map":"customs","mode":"pve","role":role}),
            )
            .unwrap();
            daily::summary(&a, db, c, q, NOW).unwrap()["community"].clone()
        };
        ingest(&a, &mut db, c, batch(vec![data(2, 1)]), NOW).unwrap();
        for i in 2..=6 {
            let other = Credential {
                id: [i; 16],
                hash: [i; 32],
            };
            register_installation(&mut db, other, NOW).unwrap();
            ingest(&a, &mut db, other, batch(vec![data(i, 1)]), NOW).unwrap();
            if i == 5 {
                assert!(report(&db, "pmc").is_null());
            }
        }
        let v = report(&db, "pmc");
        assert_eq!(v["raids"], 5);
        assert_eq!(v["xp"]["median"], 20.0);
        assert_eq!(v["xp"]["observations"], 5);
        assert_eq!(v["xp"]["value"], 20.0);
        assert_eq!(v["levels"][0]["raids"], 5);
        assert!(v["damage"].is_null());
        assert_eq!(v["weapons"][0]["kills"], 5);
        assert_eq!(v["party"]["value"], 1.0);
        assert_eq!(v["head_kill_share"]["value"], 1.0);
        assert_eq!(v["hits_per_shot"]["value"], 0.3);
        assert!(v["kd"]["value"].is_null());
        assert!(report(&db, "scav").is_null());
        let other = Credential {
            id: [2; 16],
            hash: [2; 32],
        };
        ingest(&a, &mut db, other, batch(vec![data(2, 2)]), NOW).unwrap();
        let revised = report(&db, "pmc");
        assert_eq!(revised["xp"]["value"], 40.0);
        // Existing v2 archives must give the same result after a single upgrade.
        db.execute_batch("DROP TABLE daily_facts; DROP TABLE store_identity; CREATE INDEX raids_slice ON raids(day,mode,map); PRAGMA user_version=0;").unwrap();
        daily::migrate(&mut db).unwrap();
        let identity = store_identity(&db).unwrap();
        daily::migrate(&mut db).unwrap();
        assert_eq!(store_identity(&db).unwrap(), identity);
        assert_eq!(report(&db, "pmc"), revised);
        // A v1 projection already exists; only initialize its lineage, don't
        // insert the same facts again or change history.
        db.execute_batch("DROP TABLE store_identity; PRAGMA user_version=1;")
            .unwrap();
        daily::migrate(&mut db).unwrap();
        let upgraded = store_identity(&db).unwrap();
        daily::migrate(&mut db).unwrap();
        assert_eq!(store_identity(&db).unwrap(), upgraded);
        assert_eq!(report(&db, "pmc"), revised);
        let mut extra = data(2, 1);
        extra.id = "ff".repeat(32);
        ingest(&a, &mut db, other, batch(vec![extra]), NOW).unwrap();
        let extra = report(&db, "pmc");
        assert_eq!(extra["xp"]["median"], 25.0);
        assert_eq!(extra["xp"]["installations"], 5);
        assert_eq!(extra["weapons"][0]["installations"], 5);
        let mut moved = data(2, 3);
        moved.map = "woods".into();
        ingest(&a, &mut db, other, batch(vec![moved]), NOW).unwrap();
        assert_eq!(report(&db, "pmc"), v);
        let plan:String=db.query_row("EXPLAIN QUERY PLAN SELECT install FROM daily_facts WHERE day=1 AND mode=1 AND map=1 ORDER BY install",[],|row|row.get(3)).unwrap();
        assert!(plan.contains("PRIMARY KEY"), "{plan}");
    }
    #[test]
    fn registration_is_idempotent_and_blocking_keeps_history() {
        let (a, mut db, c) = setup();
        let other = Credential {
            id: [3; 16],
            hash: [4; 32],
        };
        register_installation(&mut db, other, NOW).unwrap();
        register_installation(&mut db, other, NOW).unwrap();
        let n: i64 = db
            .query_row(
                "SELECT sum(registrations) FROM registration_daily",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(n, 1);
        ingest(&a, &mut db, c, batch(vec![raid(1, 1, None, None)]), NOW).unwrap();
        ingest(&a, &mut db, other, batch(vec![raid(1, 1, None, None)]), NOW).unwrap();
        db.execute(
            "UPDATE installations SET revoked=1 WHERE id=?1",
            [c.id.as_slice()],
        )
        .unwrap();
        assert_eq!(
            register_installation(&mut db, c, NOW),
            Err(StatusCode::UNAUTHORIZED)
        );
        assert_eq!(counts(&db), (2, 0, 0));
        let n: i64 = db
            .query_row("SELECT sum(raids) FROM global_daily", [], |r| r.get(0))
            .unwrap();
        assert_eq!(n, 2);
        assert!(verify(&db, other).is_ok());
    }
    #[test]
    fn explicit_withdrawal_removes_only_own_facts_and_rollups() {
        let (a, mut db, c) = setup();
        let other = Credential {
            id: [3; 16],
            hash: [4; 32],
        };
        register_installation(&mut db, other, NOW).unwrap();
        let make = |n, map: &str| {
            let mut r = raid(n, 1, Some("regular"), Some("survived"));
            r.map = map.into();
            r.role = Some("pmc".into());
            r
        };
        ingest(
            &a,
            &mut db,
            c,
            batch(vec![make(1, "woods"), make(2, "customs")]),
            NOW,
        )
        .unwrap();
        ingest(&a, &mut db, other, batch(vec![make(1, "woods")]), NOW).unwrap();
        let check = |db: &Connection, expected: i64| {
            for table in [
                "raids",
                "daily_facts",
                "counts",
                "scope_counts",
                "received_daily",
            ] {
                let n: i64 = db
                    .query_row(
                        &format!("SELECT count(*) FROM {table} WHERE install=?1"),
                        [c.id.as_slice()],
                        |r| r.get(0),
                    )
                    .unwrap();
                assert_eq!(
                    n,
                    expected.min(if table == "received_daily" { 1 } else { 2 }),
                    "{table}"
                );
            }
        };
        check(&db, 2);
        let bad = Credential {
            id: c.id,
            hash: [9; 32],
        };
        assert_eq!(
            revoke_installation(&mut db, bad),
            Err(StatusCode::UNAUTHORIZED)
        );
        check(&db, 2);
        // If a write fails halfway through deletion, rollback every fact/rollup.
        db.execute_batch("CREATE TRIGGER reject_delete BEFORE DELETE ON raids BEGIN SELECT RAISE(ABORT,'test rejection'); END;").unwrap();
        assert_eq!(
            revoke_installation(&mut db, c),
            Err(StatusCode::SERVICE_UNAVAILABLE)
        );
        check(&db, 2);
        db.execute_batch("DROP TRIGGER reject_delete").unwrap();
        db.execute(
            "UPDATE installations SET revoked=1 WHERE id=?1",
            [c.id.as_slice()],
        )
        .unwrap();
        revoke_installation(&mut db, c).unwrap();
        revoke_installation(&mut db, c).unwrap();
        check(&db, 0);
        assert_eq!(counts(&db), (1, 1, 1));
        let total: i64 = db
            .query_row("SELECT sum(raids) FROM global_daily", [], |r| r.get(0))
            .unwrap();
        assert_eq!(total, 1);
        assert!(verify(&db, other).is_ok());
        assert_eq!(
            register_installation(&mut db, c, NOW),
            Err(StatusCode::UNAUTHORIZED)
        );
        assert_eq!(
            ingest(&a, &mut db, c, batch(vec![make(3, "woods")]), NOW),
            Err(StatusCode::UNAUTHORIZED)
        );
        let total: i64 = db
            .query_row("SELECT sum(accepted) FROM received_global", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(total, 3);
    }
    #[test]
    fn receiver_must_be_explicitly_enabled_and_given_absolute_db() {
        let path = std::env::temp_dir().join("synthetic-app.db");
        for flag in [None, Some("0"), Some("true"), Some("yes"), Some(" 1")] {
            assert!(receiver_db(flag, Some(path.clone())).is_none());
        }
        assert!(receiver_db(Some("1"), None).is_none());
        assert!(receiver_db(Some("1"), Some(PathBuf::from("relative.db"))).is_none());
        assert_eq!(receiver_db(Some("1"), Some(path.clone())), Some(path));
    }
    #[test]
    fn distinct_raid_quota_cannot_be_bypassed_by_batch() {
        let (a, mut db, c) = setup();
        let day = (NOW - 3600000).div_euclid(DAY);
        db.execute(
            "INSERT INTO counts VALUES(?1,?2,2,0,'',512,0,0,0,0,0)",
            params![c.id.as_slice(), day],
        )
        .unwrap();
        assert_eq!(
            ingest(&a, &mut db, c, batch(vec![raid(1, 1, None, None)]), NOW),
            Err(StatusCode::UNPROCESSABLE_ENTITY)
        );
        let n: i64 = db
            .query_row("SELECT count(*) FROM raids", [], |r| r.get(0))
            .unwrap();
        assert_eq!(n, 0);
    }
    #[tokio::test]
    async fn http_entrypoint_register_retry_reopen_and_withdraw() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        async fn start_router(
            router: Router,
        ) -> (std::net::SocketAddr, tokio::task::JoinHandle<()>) {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let task = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
            (addr, task)
        }
        async fn start(a: App) -> (std::net::SocketAddr, tokio::task::JoinHandle<()>) {
            start_router(routes(a)).await
        }
        async fn call(
            addr: std::net::SocketAddr,
            method: &str,
            path: &str,
            token: Option<&str>,
            body: &str,
        ) -> String {
            let mut socket = tokio::net::TcpStream::connect(addr).await.unwrap();
            let auth = token
                .map(|v| format!("Authorization: Bearer {v}\r\n"))
                .unwrap_or_default();
            socket.write_all(format!("{method} {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\nContent-Type: application/json\r\n{auth}Content-Length: {}\r\n\r\n{body}",body.len()).as_bytes()).await.unwrap();
            let mut wire = String::new();
            tokio::time::timeout(Duration::from_secs(15), socket.read_to_string(&mut wire))
                .await
                .unwrap()
                .unwrap();
            wire
        }
        fn status(wire: &str, n: u16) {
            assert!(wire.starts_with(&format!("HTTP/1.1 {n}")), "{wire}")
        }
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let db = std::env::temp_dir().join(format!(
            "tarkov-app-synthetic-{}-{nonce}.sqlite",
            std::process::id()
        ));
        assert!(!db.exists());
        let a = App {
            db: db.clone(),
            config: crate::config::Config::from_map(&HashMap::new()),
            reserve: 0,
            pilot: false,
            gate: Arc::new(Semaphore::new(1)),
            admission: Arc::new(Semaphore::new(32)),
            limits: Arc::new(Mutex::new(Limits::new())),
        };
        let token = format!("{}.{}", "01".repeat(16), "02".repeat(32));
        let reg = r#"{"version":2}"#;
        assert!(open(&a).is_err());
        assert!(!db.exists());
        // A DB path alone never accepts real or synthetic requests, even when
        // the launcher mistakenly retains configuration from a prior pilot.
        let (off_addr, off_task) =
            start_router(configured_router(a.config.clone(), None, Some(db.clone()))).await;
        status(
            &call(off_addr, "POST", "/api/app/v2/register", Some(&token), reg).await,
            404,
        );
        status(
            &call(off_addr, "POST", "/api/app/v2/raids", Some(&token), reg).await,
            404,
        );
        assert!(!db.exists());
        off_task.abort();
        let _ = off_task.await;
        let stale = db.with_extension("sqlite-wal");
        std::fs::write(&stale, b"stale").unwrap();
        assert!(create_db(&db).is_err());
        std::fs::remove_file(stale).unwrap();
        create_db(&db).unwrap();
        assert!(create_db(&db).is_err());
        {
            let conn = Connection::open(&db).unwrap();
            conn.pragma_update(None, "application_id", 0x54415044i64)
                .unwrap();
        }
        assert!(open(&a).is_err());
        {
            let conn = Connection::open(&db).unwrap();
            conn.pragma_update(None, "application_id", DB_ID).unwrap();
        }
        let (addr, task) = start(a.clone()).await;
        status(&call(addr, "GET", "/api/app/v2/stats", None, "").await, 401);
        status(
            &call(addr, "POST", "/api/app/v2/register", Some(&token), reg).await,
            204,
        );
        status(
            &call(addr, "POST", "/api/app/v2/register", Some(&token), reg).await,
            204,
        );
        let registration = "/api/app/v2/register";
        for _ in 2..8 {
            status(
                &call(addr, "POST", registration, Some(&token), reg).await,
                204,
            );
        }
        let busy = call(addr, "POST", registration, Some(&token), reg).await;
        status(&busy, 429);
        assert!(busy.to_ascii_lowercase().contains("retry-after: 60"));
        let held = a.gate.clone().acquire_owned().await.unwrap();
        let wait = call(addr, "GET", "/api/app/v2/stats", Some(&token), "");
        let (reply, _) = tokio::join!(wait, async {
            tokio::time::timeout(Duration::from_secs(3), async {
                while a.admission.available_permits() == 32 {
                    tokio::task::yield_now().await;
                }
            })
            .await
            .unwrap();
            drop(held);
        });
        status(&reply, 200);
        let full = a.admission.clone().acquire_many_owned(32).await.unwrap();
        status(
            &call(addr, "GET", "/api/app/v2/stats", Some(&token), "").await,
            503,
        );
        status(
            &call(addr, "POST", "/api/app/v2/raids", Some(&token), "").await,
            503,
        );
        drop(full);
        // Synthetic client outbox packet, with a fresh timestamp for the HTTP test.
        let mut r: serde_json::Value = serde_json::from_str(r#"{"ended_at":null,"estimated_end":null,"fast_reconnects":0,"id":"285a7ffd0d44d228993295798c898d7ef3ba4f5432fd123f40279cc27e2fc880","map":"woods","mode":null,"outcome":null,"preparation":null,"reconnects":0,"revision":1,"role":"pmc","screen_seconds":54,"started_at":1798521000000,"stats":{"bodies":null,"damage":null,"details":[],"fatal_hit":null,"fractures":null,"gear":null,"headshots":null,"health_centi":null,"hits":null,"kills":null,"meters":null,"mods":null,"pmc_level":52,"safes":null,"seconds":null,"shots":null,"victims":[],"weapons":null,"xp":168}}"#).unwrap();
        r["started_at"] = json!(crate::now_ms() - 60_000);
        r["mode"] = json!("pve");
        r["map"] = json!("end-of-the-line");
        r["stats"]["xp_parts"] = json!({"combat":100,"eliminations":80,"headshots":20});
        let batch = json!({"version":2,"raids":[r]}).to_string();
        // Simulate a lost ACK: send the complete packet, close the connection
        // before reading its response, and verify that the retry is idempotent.
        {
            let mut socket = tokio::net::TcpStream::connect(addr).await.unwrap();
            socket.write_all(format!("POST /api/app/v2/raids HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\nAuthorization: Bearer {token}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{batch}",batch.len()).as_bytes()).await.unwrap();
            tokio::time::timeout(Duration::from_secs(30), async {
                // Observe commitment through the actual API, not an extra raw
                // SQLite connection contending with the server's writer.
                for _ in 0..15 {
                    let wire =
                        call(addr, "GET", "/api/app/v2/stats?mode=pve", Some(&token), "").await;
                    if wire.starts_with("HTTP/1.1 200") {
                        let value: serde_json::Value =
                            serde_json::from_str(wire.split_once("\r\n\r\n").unwrap().1).unwrap();
                        if value["own"]["raids"] == 1 {
                            return;
                        }
                    } else {
                        status(&wire, 503);
                    }
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
                panic!("lost-ack packet was not committed within bounded API retries");
            })
            .await
            .unwrap();
            drop(socket);
        }
        // The real API can be temporarily unavailable while the event is already
        // committed. The outbox retries the exact same revision after backpressure.
        let held = a.admission.clone().acquire_many_owned(32).await.unwrap();
        status(
            &call(addr, "POST", "/api/app/v2/raids", Some(&token), &batch).await,
            503,
        );
        drop(held);
        status(
            &call(addr, "POST", "/api/app/v2/raids", Some(&token), &batch).await,
            204,
        );
        status(
            &call(addr, "POST", "/api/app/v2/raids", Some(&token), &batch).await,
            204,
        );
        task.abort();
        let _ = task.await;
        {
            let conn = Connection::open(&db).unwrap();
            let n: i64 = conn
                .query_row("SELECT count(*) FROM raids", [], |row| row.get(0))
                .unwrap();
            let accepted: i64 = conn
                .query_row("SELECT sum(accepted) FROM received_global", [], |row| {
                    row.get(0)
                })
                .unwrap();
            assert_eq!((n, accepted), (1, 1));
        }
        let (addr, task) = start(App {
            limits: Arc::new(Mutex::new(Limits::new())),
            ..a
        })
        .await;
        let body = call(addr, "GET", "/api/app/v2/stats?mode=pve", Some(&token), "").await;
        status(&body, 200);
        assert!(body.contains("cache-control: no-store"));
        let value: serde_json::Value =
            serde_json::from_str(body.split_once("\r\n\r\n").unwrap().1).unwrap();
        assert_eq!(value["own"]["raids"], 1);
        assert!(value["community"].is_null());
        status(
            &call(addr, "POST", "/api/app/v2/delete", None, reg).await,
            401,
        );
        let wrong = format!("{}.{}", "01".repeat(16), "03".repeat(32));
        status(
            &call(addr, "POST", "/api/app/v2/delete", Some(&wrong), reg).await,
            401,
        );
        let path = format!(
            "/api/app/v2/daily?mode=pve&map=customs&role=pmc&day={}",
            crate::now_ms() / DAY
        );
        status(&call(addr, "GET", &path, None, "").await, 401);
        status(&call(addr, "GET", &path, Some(&token), "").await, 200);
        for _ in 0..2 {
            status(
                &call(addr, "POST", "/api/app/v2/delete", Some(&token), reg).await,
                204,
            );
        }
        status(
            &call(addr, "GET", "/api/app/v2/stats?mode=pve", Some(&token), "").await,
            401,
        );
        status(&call(addr, "GET", &path, Some(&token), "").await, 401);
        status(
            &call(addr, "POST", "/api/app/v2/raids", Some(&token), &batch).await,
            401,
        );
        status(
            &call(addr, "POST", registration, Some(&token), reg).await,
            401,
        );
        {
            let conn = Connection::open(&db).unwrap();
            for table in [
                "raids",
                "daily_facts",
                "counts",
                "scope_counts",
                "global_daily",
                "received_daily",
            ] {
                let n: i64 = conn
                    .query_row(&format!("SELECT count(*) FROM {table}"), [], |row| {
                        row.get(0)
                    })
                    .unwrap();
                assert_eq!(n, 0, "{table}");
            }
            let status: i64 = conn
                .query_row("SELECT revoked FROM installations", [], |row| row.get(0))
                .unwrap();
            assert_eq!(status, 2);
        }
        task.abort();
        let _ = task.await;
        for suffix in ["", "-wal", "-shm"] {
            let mut path = db.as_os_str().to_os_string();
            path.push(suffix);
            let _ = std::fs::remove_file(path);
        }
    }
    #[test]
    fn received_day_budget_bounds_backdated_data() {
        let (a, mut db, c) = setup();
        db.execute(
            "INSERT INTO received_daily VALUES(?1,?2,5000)",
            params![c.id.as_slice(), NOW.div_euclid(DAY)],
        )
        .unwrap();
        let mut r = raid(1, 1, None, None);
        r.started_at -= 100 * DAY;
        assert_eq!(
            ingest(&a, &mut db, c, batch(vec![r]), NOW),
            Err(StatusCode::TOO_MANY_REQUESTS)
        );
        assert_eq!(counts(&db), (0, 0, 0));
    }
    #[test]
    fn registration_windows_and_daily_cap() {
        let (a, mut db, c) = setup();
        for _ in 0..8 {
            allow(&a, c, Some("local".into())).unwrap();
        }
        assert_eq!(
            allow(&a, c, Some("local".into())),
            Err(StatusCode::TOO_MANY_REQUESTS)
        );
        allow(&a, c, None).unwrap();
        allow(&a, c, Some("other".into())).unwrap();
        {
            let mut l = a.limits.lock().unwrap();
            assert_eq!(l.registrations, 9);
            l.registrations = 600;
        }
        assert_eq!(
            allow(&a, c, Some("other".into())),
            Err(StatusCode::TOO_MANY_REQUESTS)
        );
        {
            let mut l = a.limits.lock().unwrap();
            l.start -= Duration::from_secs(61);
        }
        allow(&a, c, Some("local".into())).unwrap();
        db.execute(
            "INSERT INTO registration_daily VALUES(?1,20000)",
            [NOW / DAY],
        )
        .unwrap();
        register_installation(&mut db, c, NOW).unwrap();
        let other = Credential {
            id: [6; 16],
            hash: [7; 32],
        };
        assert_eq!(
            register_installation(&mut db, other, NOW),
            Err(StatusCode::TOO_MANY_REQUESTS)
        );
        assert!(verify(&db, other).is_err());
        register_installation(&mut db, other, NOW + DAY).unwrap();
    }
    #[test]
    fn ocr_unknowns_do_not_change_retry_identity_or_count_as_zero() {
        let (a, mut db, c) = setup();
        let packet = || {
            let mut r = raid(1, 1, Some("regular"), Some("survived"));
            r.role = Some("pmc".into());
            r.stats = Some(
                serde_json::from_value(json!({"kills":101,"shots":10000,
            "hits":7,"damage":100001,"xp":1000000,"details":[],"victims":[]}))
                .unwrap(),
            );
            r
        };
        ingest(&a, &mut db, c, batch(vec![packet()]), NOW).unwrap();
        ingest(&a, &mut db, c, batch(vec![packet()]), NOW).unwrap();
        let valid:i64=db.query_row("SELECT count(*) FROM daily_facts WHERE kills IS NULL AND xp IS NULL AND shots IS NULL AND damage IS NULL AND hits=7",[],|row|row.get(0)).unwrap();
        assert_eq!(valid, 1);
        let known: i64 = db
            .query_row("SELECT sum(known_kills) FROM global_daily", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(known, 0);
        let mut r = packet();
        r.stats.as_mut().unwrap().kills = Some(102);
        assert_eq!(
            ingest(&a, &mut db, c, batch(vec![r]), NOW),
            Err(StatusCode::CONFLICT)
        );
        let mut r = packet();
        r.revision = 2;
        let s = r.stats.as_mut().unwrap();
        s.kills = Some(0);
        s.shots = Some(1);
        s.headshots = Some(1);
        filter_ocr(&mut r);
        assert_eq!(r.stats.as_ref().unwrap().headshots, None);
        ingest(&a, &mut db, c, batch(vec![r]), NOW).unwrap();
        let valid: i64 = db
            .query_row(
                "SELECT count(*) FROM daily_facts WHERE kills=0 AND shots=1 AND hits=7",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(valid, 1);
    }
    #[test]
    fn last_daily_slot_is_atomic_and_retries_are_free() {
        let (a, mut db, c) = setup();
        db.execute("INSERT INTO received_global VALUES(?1,999999)", [NOW / DAY])
            .unwrap();
        let make = |i| raid(i, 1, None, None);
        assert_eq!(
            ingest(&a, &mut db, c, batch(vec![make(1), make(2)]), NOW),
            Err(StatusCode::TOO_MANY_REQUESTS)
        );
        assert_eq!(counts(&db), (0, 0, 0));
        for _ in 0..2 {
            ingest(&a, &mut db, c, batch(vec![make(1)]), NOW).unwrap();
        }
        assert_eq!(
            ingest(&a, &mut db, c, batch(vec![make(2)]), NOW),
            Err(StatusCode::TOO_MANY_REQUESTS)
        );
        assert_eq!(counts(&db), (1, 0, 0));
    }

    #[test]
    fn pilot_hard_cap_and_backup_gate() {
        let (mut a, db, _) = setup();
        let pages: i64 = db
            .pragma_query_value(None, "page_count", |r| r.get(0))
            .unwrap();
        let size: i64 = db
            .pragma_query_value(None, "page_size", |r| r.get(0))
            .unwrap();
        assert!(pilot_limit(&db, size).is_err());
        pilot_limit(&db, pages * size).unwrap();
        let err = db
            .execute(
                "INSERT INTO installations VALUES(randomblob(1048576),zeroblob(32),0)",
                [],
            )
            .unwrap_err();
        assert_eq!(err.sqlite_error_code(), Some(rusqlite::ErrorCode::DiskFull));
        a.pilot = true;
        a.db = std::env::temp_dir()
            .join(format!(
                "app-cap-{}-{}",
                std::process::id(),
                crate::now_ms()
            ))
            .join("app.db");
        std::fs::create_dir(a.db.parent().unwrap()).unwrap();
        create_db(&a.db).unwrap();
        let store = {
            let db = Connection::open(&a.db).unwrap();
            store_identity(&db)
                .unwrap()
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect::<String>()
        };
        assert_eq!(disk(&a), Err(StatusCode::SERVICE_UNAVAILABLE));
        let receipt = a.db.with_file_name("pc-verified");
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let valid = json!({"format":2,"store_id":store,"started":now-1,"verified":now,"bytes":4096,"archive_bytes":100,
            "sha256":"00".repeat(32),"archive_sha256":"01".repeat(32),
            "totals":{"installations":0,"raids":0,"daily_facts":0}});
        for malformed in [
            b"".as_slice(),
            b"synthetic".as_slice(),
            b"{}".as_slice(),
            &vec![b' '; 4097],
        ] {
            std::fs::write(&receipt, malformed).unwrap();
            assert_eq!(disk(&a), Err(StatusCode::SERVICE_UNAVAILABLE));
        }
        for (field, value) in [
            ("started", json!(now - 48 * 3600 - 2)),
            ("verified", json!(now + 1)),
            ("archive_sha256", json!("bad")),
            ("bytes", json!(0)),
            ("archive_bytes", json!(999_999_999)),
            ("format", json!(1)),
            ("store_id", json!("00".repeat(16))),
        ] {
            let mut bad = valid.clone();
            bad[field] = value;
            // Every rewrite has a fresh mtime, which must not authorize stale contents.
            std::fs::write(&receipt, bad.to_string()).unwrap();
            assert_eq!(disk(&a), Err(StatusCode::SERVICE_UNAVAILABLE), "{field}");
        }
        std::fs::write(&receipt, valid.to_string()).unwrap();
        disk(&a).unwrap();
        #[cfg(unix)]
        {
            let target = receipt.with_file_name("real-receipt");
            std::fs::rename(&receipt, &target).unwrap();
            std::os::unix::fs::symlink(&target, &receipt).unwrap();
            assert_eq!(disk(&a), Err(StatusCode::SERVICE_UNAVAILABLE));
            std::fs::remove_file(&target).unwrap();
        }
        std::fs::remove_file(receipt).unwrap();
        std::fs::remove_file(&a.db).unwrap();
        std::fs::remove_dir(a.db.parent().unwrap()).unwrap();
    }
}
