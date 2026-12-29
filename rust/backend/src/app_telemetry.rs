use axum::{
    Json, Router,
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
    gate: Arc<Semaphore>,
    limits: Arc<Mutex<Limits>>,
}
struct Limits {
    start: Instant,
    total: u32,
    registrations: u32,
    clients: HashMap<[u8; 16], u32>,
}
impl Limits {
    fn new() -> Self {
        Self {
            start: Instant::now(),
            total: 0,
            registrations: 0,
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
fn allow(a: &App, c: Credential, registration: bool) -> R<()> {
    let mut l = a.limits.lock().map_err(unavailable)?;
    if l.start.elapsed() >= Duration::from_secs(60) {
        *l = Limits::new();
    }
    if l.total >= 30_000 || registration && l.registrations >= 600 {
        return Err(StatusCode::TOO_MANY_REQUESTS);
    }
    l.total += 1;
    if registration {
        l.registrations += 1;
    }
    let n = l.clients.entry(c.id).or_default();
    if *n >= 120 {
        return Err(StatusCode::TOO_MANY_REQUESTS);
    }
    *n += 1;
    Ok(())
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
fn disk(a: &App) -> R<()> {
    let free =
        free_space(a.db.parent().ok_or(StatusCode::SERVICE_UNAVAILABLE)?).map_err(unavailable)?;
    if free < a.reserve.saturating_add(32 * 1024 * 1024) {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    Ok(())
}
fn open(a: &App) -> R<Connection> {
    let mut db = Connection::open(&a.db).map_err(unavailable)?;
    db.busy_timeout(Duration::from_millis(500))
        .map_err(unavailable)?;
    let id: i64 = db
        .pragma_query_value(None, "application_id", |r| r.get(0))
        .map_err(unavailable)?;
    if id == 0 {
        let n: i64 = db
            .query_row(
                "SELECT count(*) FROM sqlite_schema WHERE name NOT LIKE 'sqlite_%'",
                [],
                |r| r.get(0),
            )
            .map_err(unavailable)?;
        if n != 0 {
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
        let t = db.transaction().map_err(unavailable)?;
        t.execute_batch(SCHEMA).map_err(unavailable)?;
        t.pragma_update(None, "application_id", DB_ID)
            .map_err(unavailable)?;
        t.commit().map_err(unavailable)?;
    } else if id != DB_ID {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    db.pragma_update(None, "journal_mode", "WAL")
        .map_err(unavailable)?;
    db.pragma_update(None, "synchronous", "FULL")
        .map_err(unavailable)?;
    db.pragma_update(None, "foreign_keys", "ON")
        .map_err(unavailable)?;
    Ok(db)
}
#[allow(deprecated)] // ring 0.17 pinned constant-time digest equality
fn verify(db: &Connection, c: Credential, allow_revoked: bool) -> R<()> {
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
        && (revoked == 0 || allow_revoked)
    {
        return Ok(());
    }
    Err(StatusCode::UNAUTHORIZED)
}
async fn job<F>(a: App, h: HeaderMap, reg: bool, write: bool, f: F) -> Response
where
    F: FnOnce(&App, &mut Connection, Credential) -> R<Response> + Send + 'static,
{
    let c = match credential(&h) {
        Ok(c) => c,
        Err(e) => return e.into_response(),
    };
    if let Err(e) = allow(&a, c, reg) {
        return (e, [("retry-after", "60")]).into_response();
    }
    let Ok(permit) = a.gate.clone().try_acquire_owned() else {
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
        verify(&tx, c, false)?;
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
async fn register(State(a): State<App>, h: HeaderMap, Json(v): Json<Version>) -> Response {
    if v.version != 2 {
        return StatusCode::BAD_REQUEST.into_response();
    }
    job(a, h, true, true, |_, db, c| {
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
    reconnects: u32,
    fast_reconnects: u32,
    outcome: Option<String>,
    role: Option<String>,
    screen_seconds: Option<u32>,
    preparation: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    in_party: Option<bool>,
    stats: Option<Stats>,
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
                    d.distance_dm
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
        r.in_party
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
        .filter(|v| matches!(v.len(), 11 | 12) && v[0] == 1)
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
                .filter(|v| v.len() == 5)
                .ok_or(StatusCode::BAD_REQUEST)?;
            details.push(json!({"index":x[0],"weapon":label(&x[1],&weapon_codes)?,"elapsed":x[2],"hit":label(&x[3],ZONES)?,"distance_dm":x[4]}))
        }
        obj.insert("victims".into(), json!(victims));
        obj.insert("details".into(), json!(details));
        serde_json::Value::Object(obj)
    };
    let id = id
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<Vec<_>>()
        .join("");
    serde_json::from_value(json!({"id":id,"revision":revision,"map":MAPS.get(map.wrapping_sub(1)).ok_or(StatusCode::BAD_REQUEST)?,
         "mode":if mode==0{None}else{Some(*MODES.get(mode-1).ok_or(StatusCode::BAD_REQUEST)?)},
         "started_at":v[1],"ended_at":v[2],"estimated_end":v[3],"reconnects":v[4],"fast_reconnects":v[5],
         "outcome":label(&v[6],OUTCOMES)?,"role":label(&v[7],ROLES)?,"screen_seconds":v[8],"preparation":v[9],"stats":stats,"in_party":v.get(11)})).map_err(invalid)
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
#[derive(Clone, Copy)]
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
fn ingest(a: &App, db: &mut Connection, c: Credential, b: Batch, now: i64) -> R<()> {
    verify(db, c, false)?;
    if b.version != 2 || b.raids.is_empty() || b.raids.len() > 100 {
        return Err(StatusCode::BAD_REQUEST);
    }
    let mut seen = HashSet::new();
    let tx = db.transaction().map_err(unavailable)?;
    let mut changed = 0i64;
    for r in b.raids {
        let (id, map, mode) = validate(&r, now)?;
        if !seen.insert(id) {
            return Err(StatusCode::BAD_REQUEST);
        }
        let packed = serde_json::to_vec(&r).map_err(invalid)?;
        let hash = Sha256::digest(&packed);
        let previous=tx.query_row("SELECT revision, fingerprint,day,map,mode,cycle,known_outcome,survived,killed,kills,known_kills FROM raids WHERE install=?1 AND id=?2",params![c.id.as_slice(),id.as_slice()],|row|Ok((row.get::<_,i64>(0)?,row.get::<_,Vec<u8>>(1)?,row.get::<_,String>(5)?,Counts{day:row.get(2)?,map:row.get(3)?,mode:row.get(4)?,known:row.get(6)?,survived:row.get(7)?,killed:row.get(8)?,kills:row.get(9)?,known_kills:row.get(10)?}))).optional().map_err(unavailable)?;
        if let Some((rev, fp, cy, old)) = previous {
            if rev > r.revision as i64 {
                continue;
            }
            if rev == r.revision as i64 {
                if fp.as_slice() != hash.as_slice() {
                    return Err(StatusCode::CONFLICT);
                }
                continue;
            }
            adjust(&tx, &c.id, &cy, old, -1)?;
        }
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
        adjust(&tx, &c.id, &cy, counts, 1)?;
        changed += 1;
    }
    // Real receive-day budgets cannot be bypassed by claiming old raid dates.
    if changed > 0 {
        let day = now.div_euclid(DAY);
        let previous:i64=tx.query_row("SELECT coalesce((SELECT accepted FROM received_daily WHERE install=?1 AND day=?2),0)",params![c.id.as_slice(),day],|r|r.get(0)).map_err(unavailable)?;
        let global: i64 = tx
            .query_row(
                "SELECT coalesce((SELECT accepted FROM received_global WHERE day=?1),0)",
                [day],
                |r| r.get(0),
            )
            .map_err(unavailable)?;
        if previous + changed > 5000 || global + changed > 1_000_000 {
            return Err(StatusCode::TOO_MANY_REQUESTS);
        }
        tx.execute("INSERT INTO received_daily VALUES(?1,?2,?3) ON CONFLICT(install,day) DO UPDATE SET accepted=accepted+excluded.accepted",params![c.id.as_slice(),day,changed]).map_err(unavailable)?;
        tx.execute("INSERT INTO received_global VALUES(?1,?2) ON CONFLICT(day) DO UPDATE SET accepted=accepted+excluded.accepted",params![day,changed]).map_err(unavailable)?;
    }
    tx.commit().map_err(unavailable)
}
async fn raids(State(a): State<App>, h: HeaderMap, Json(b): Json<Batch>) -> Response {
    job(a, h, false, true, move |a, db, c| {
        ingest(a, db, c, b, crate::now_ms())?;
        Ok(StatusCode::NO_CONTENT.into_response())
    })
    .await
}
// A revoked credential is retained as a tombstone so it cannot re-register.
fn revoke_installation(db: &mut Connection, c: Credential) -> R<()> {
    verify(db, c, true)?;
    let tx = db.transaction().map_err(unavailable)?;
    tx.execute("DELETE FROM counts WHERE install=?1", [c.id.as_slice()])
        .map_err(unavailable)?;
    tx.execute("DELETE FROM raids WHERE install=?1", [c.id.as_slice()])
        .map_err(unavailable)?;
    tx.execute(
        "UPDATE installations SET revoked=1 WHERE id=?1",
        [c.id.as_slice()],
    )
    .map_err(unavailable)?;
    tx.execute(
        "DELETE FROM received_daily WHERE install=?1",
        [c.id.as_slice()],
    )
    .map_err(unavailable)?;
    tx.commit().map_err(unavailable)
}
async fn delete(State(a): State<App>, h: HeaderMap, Json(v): Json<Version>) -> Response {
    if v.version != 2 {
        return StatusCode::BAD_REQUEST.into_response();
    }
    job(a, h, false, false, |a, db, c| {
        verify(db, c, true)?;
        // Keep explicit deletion available below the normal ingest reserve.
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
    verify(db, c, false)?;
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
        db.query_row("SELECT coalesce(sum(raids),0),coalesce(sum(known_outcome),0),coalesce(sum(survived),0),coalesce(sum(killed),0),coalesce(sum(kills),0),coalesce(sum(known_kills),0) FROM scope_counts WHERE (?1=0 OR mode=?1) AND (?2=0 OR map=?2) AND (?3='' OR cycle=?3) AND (?4=0 OR install=?5)",params![mode,map,cy,own,c.id.as_slice()],|r|Ok(Totals{raids:r.get(0)?,known_outcome:r.get(1)?,survived:r.get(2)?,killed:r.get(3)?,kills:r.get(4)?,known_kills:r.get(5)?})).map_err(unavailable)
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
    let community = total(false)?;
    let (participants,higher):(i64,i64)=db.query_row("SELECT count(*),coalesce(sum(n>?4),0) FROM (SELECT sum(raids) AS n FROM scope_counts WHERE (?1=0 OR mode=?1) AND (?2=0 OR map=?2) AND (?3='' OR cycle=?3) GROUP BY install)",params![mode,map,cy,own.raids],|r|Ok((r.get(0)?,r.get(1)?))).map_err(unavailable)?;
    Ok(Json(json!({"version":2,"today":top(now.div_euclid(DAY))?,"yesterday":top(now.div_euclid(DAY)-1)?,"own":own,"community":(participants>=5).then_some(community),"rank":{"position":(participants>=5&&own.raids>0).then_some(higher+1),"participants":(participants>=5).then_some(participants)}})).into_response())
}
async fn stats(State(a): State<App>, h: HeaderMap, Query(q): Query<StatsQuery>) -> Response {
    job(a, h, false, false, move |a, db, c| {
        stats_data(a, db, c, q, crate::now_ms())
    })
    .await
}
pub(crate) fn router(config: crate::config::Config) -> Router {
    let Some(db) = std::env::var_os("APP_TELEMETRY_DB")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute() && p.file_name().is_some())
    else {
        return Router::new();
    };
    let reserve = std::env::var("APP_TELEMETRY_RESERVE_BYTES")
        .ok()
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(5 * 1024 * 1024 * 1024);
    let a = App {
        db,
        config,
        reserve,
        gate: Arc::new(Semaphore::new(1)),
        limits: Arc::new(Mutex::new(Limits::new())),
    };
    routes(a)
}
fn routes(a: App) -> Router {
    Router::new()
        .route("/api/app/v2/register", post(register))
        .route("/api/app/v2/raids", post(raids))
        .route("/api/app/v2/delete", post(delete))
        .route("/api/app/v2/stats", get(stats))
        .layer(DefaultBodyLimit::max(MAX_BODY))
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
            gate: Arc::new(Semaphore::new(1)),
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
        assert_eq!(verify(&db, bad, false), Err(StatusCode::UNAUTHORIZED));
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
    fn archive_roundtrip_preserves_structured_fields_and_unknown() {
        let (a, mut db, c) = setup();
        let mut record = raid(1, 1, Some("regular"), Some("killed"));
        record.in_party = Some(true);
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
            }],
        });
        let expected = serde_json::to_value(&record).unwrap();
        use std::io::Write;
        let mut legacy: serde_json::Value = serde_json::from_slice(&compact(&record)).unwrap();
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
        for i in 1..=5u8 {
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
        assert_eq!(v["rank"]["position"], 1);
        assert_eq!(v["today"][0]["raids"], 5);
    }
    #[test]
    fn registration_and_own_revocation_are_idempotent() {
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
        revoke_installation(&mut db, c).unwrap();
        revoke_installation(&mut db, c).unwrap();
        assert_eq!(
            register_installation(&mut db, c, NOW),
            Err(StatusCode::UNAUTHORIZED)
        );
        assert_eq!(counts(&db), (1, 0, 0));
        let n: i64 = db
            .query_row("SELECT sum(raids) FROM global_daily", [], |r| r.get(0))
            .unwrap();
        assert_eq!(n, 1);
        assert!(verify(&db, other, false).is_ok());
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
    async fn http_entrypoint_register_retry_reopen_stats_and_delete() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        async fn start(a: App) -> (std::net::SocketAddr, tokio::task::JoinHandle<()>) {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let task = tokio::spawn(async move { axum::serve(listener, routes(a)).await.unwrap() });
            (addr, task)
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
            gate: Arc::new(Semaphore::new(1)),
            limits: Arc::new(Mutex::new(Limits::new())),
        };
        let token = format!("{}.{}", "01".repeat(16), "02".repeat(32));
        let reg = r#"{"version":2}"#;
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
        // Synthetic client outbox packet, with a fresh timestamp for the HTTP test.
        let mut r: serde_json::Value = serde_json::from_str(r#"{"ended_at":null,"estimated_end":null,"fast_reconnects":0,"id":"285a7ffd0d44d228993295798c898d7ef3ba4f5432fd123f40279cc27e2fc880","map":"woods","mode":null,"outcome":null,"preparation":null,"reconnects":0,"revision":1,"role":"pmc","screen_seconds":54,"started_at":1798521000000,"stats":{"bodies":null,"damage":null,"details":[],"fatal_hit":null,"fractures":null,"gear":null,"headshots":null,"health_centi":null,"hits":null,"kills":null,"meters":null,"mods":null,"pmc_level":52,"safes":null,"seconds":null,"shots":null,"victims":[],"weapons":null,"xp":168}}"#).unwrap();
        r["started_at"] = json!(crate::now_ms() - 60_000);
        r["mode"] = json!("pve");
        r["map"] = json!("end-of-the-line");
        r["stats"]["xp_parts"] = json!({"combat":100,"eliminations":80,"headshots":20});
        let batch = json!({"version":2,"raids":[r]}).to_string();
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
        let (addr, task) = start(a).await;
        let body = call(addr, "GET", "/api/app/v2/stats?mode=pve", Some(&token), "").await;
        status(&body, 200);
        assert!(body.contains("cache-control: no-store"));
        let value: serde_json::Value =
            serde_json::from_str(body.split_once("\r\n\r\n").unwrap().1).unwrap();
        assert_eq!(value["own"]["raids"], 1);
        assert!(value["community"].is_null());
        status(
            &call(addr, "POST", "/api/app/v2/delete", Some(&token), reg).await,
            204,
        );
        status(
            &call(addr, "POST", "/api/app/v2/delete", Some(&token), reg).await,
            204,
        );
        status(
            &call(addr, "POST", "/api/app/v2/register", Some(&token), reg).await,
            401,
        );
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
}
