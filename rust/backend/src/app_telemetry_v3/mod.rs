//! APP v3 write-only receiver. Shared wire bounds/codebooks are ported
//! from the independently reviewed synthetic receiver; legacy v2 routes are
//! never mounted by this production successor.
use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, Extension, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::post,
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
fn source(h: &HeaderMap, trusted: &str) -> Option<String> {
    let mut values = h.get_all(trusted).iter();
    let value = values.next()?;
    if values.next().is_some() {
        return None;
    }
    value
        .to_str()
        .ok()?
        .parse::<std::net::IpAddr>()
        .ok()
        .map(|x| x.to_string())
}
#[derive(Clone)]
struct Admission {
    proxy_key: Option<[u8; 32]>,
    admission: Arc<Semaphore>,
    limits: Arc<Mutex<Limits>>,
}
struct Limits {
    start: Instant,
    total: u32,
    registrations: u32,
    sources: HashMap<String, u32>,
    clients: HashMap<[u8; 16], u32>,
    privacy_total: u32,
    privacy_sources: HashMap<String, u32>,
    privacy_clients: HashMap<[u8; 16], u32>,
}
impl Limits {
    fn new() -> Self {
        Self {
            start: Instant::now(),
            total: 0,
            registrations: 0,
            sources: HashMap::new(),
            clients: HashMap::new(),
            privacy_total: 0,
            privacy_sources: HashMap::new(),
            privacy_clients: HashMap::new(),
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
fn allow(
    a: &Admission,
    c: Credential,
    registration_source: Option<String>,
    privacy_source: Option<String>,
) -> R<()> {
    let mut l = a.limits.lock().map_err(unavailable)?;
    if l.start.elapsed() >= Duration::from_secs(60) {
        *l = Limits::new();
    }
    // A one-time privacy proof is a distinct, small, explicit operation.
    // Keep an independent bounded minute map, even for guessed credentials.
    if let Some(source) = privacy_source {
        if l.privacy_total >= 100
            || l.privacy_clients.get(&c.id).copied().unwrap_or(0) >= 3
            || l.privacy_sources.get(&source).copied().unwrap_or(0) >= 5
        {
            return Err(StatusCode::TOO_MANY_REQUESTS);
        }
        l.privacy_total += 1;
        *l.privacy_clients.entry(c.id).or_default() += 1;
        *l.privacy_sources.entry(source).or_default() += 1;
        return Ok(());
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
#[allow(deprecated)]
async fn admit(
    State((a, trusted)): State<(Admission, Arc<String>)>,
    mut req: axum::extract::Request,
    next: axum::middleware::Next,
) -> Response {
    if let Some(expected) = a.proxy_key {
        let mut values = req.headers().get_all("x-app-v3-proxy").iter();
        let actual = values
            .next()
            .and_then(|v| v.to_str().ok())
            .and_then(hex::<32>);
        if values.next().is_some()
            || !actual.is_some_and(|x| {
                ring::constant_time::verify_slices_are_equal(&x, &expected).is_ok()
            })
            || source(req.headers(), &trusted).is_none()
        {
            return StatusCode::FORBIDDEN.into_response();
        }
    } else {
        #[cfg(not(test))]
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    }
    let c = match credential(req.headers()) {
        Ok(c) => c,
        Err(e) => return e.into_response(),
    };
    let privacy = req.uri().path() == "/api/app/v3/privacy/confirm";
    let registration_source = req
        .uri()
        .path()
        .ends_with("/register")
        .then(|| source(req.headers(), &trusted).unwrap_or_else(|| "unknown".into()));
    let privacy_source =
        privacy.then(|| source(req.headers(), &trusted).unwrap_or_else(|| "unknown".into()));
    if let Err(e) = allow(&a, c, registration_source, privacy_source) {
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
            axum::body::to_bytes(body, if privacy { 1024 } else { MAX_BODY }),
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
#[cfg(unix)]
fn volume_total(p: &Path) -> R<u64> {
    use std::os::unix::ffi::OsStrExt;
    let c = std::ffi::CString::new(p.as_os_str().as_bytes()).map_err(unavailable)?;
    let mut v = std::mem::MaybeUninit::<libc::statvfs>::uninit();
    if unsafe { libc::statvfs(c.as_ptr(), v.as_mut_ptr()) } != 0 {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    let v = unsafe { v.assume_init() };
    u64::try_from(u128::from(v.f_blocks) * u128::from(v.f_frsize)).map_err(unavailable)
}
#[cfg(windows)]
fn volume_total(p: &Path) -> R<u64> {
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
    let path: Vec<u16> = p.as_os_str().encode_wide().chain([0]).collect();
    let mut total = 0;
    if unsafe {
        GetDiskFreeSpaceExW(
            path.as_ptr(),
            std::ptr::null_mut(),
            &mut total,
            std::ptr::null_mut(),
        )
    } == 0
    {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    Ok(total)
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
    xp: Option<u32>,
    // Omit absent levels so retries keep their pre-extension fingerprint.
    #[serde(skip_serializing_if = "Option::is_none")]
    pmc_level: Option<u8>,
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    xp_parts: std::collections::BTreeMap<String, u32>,
    headshots: Option<u32>,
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
    include_str!("../telemetry_weapons_v1.txt")
        .lines()
        .any(|code| code == v)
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
            || s.xp_parts
                .iter()
                .any(|(key, value)| key != "combat" || *value > 999999)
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
                    || d.distance_dm.is_some_and(|n| n > 100_000)
            })
            || [s.kills, s.headshots]
                .into_iter()
                .flatten()
                .any(|x| x > 1000)
            || [s.shots, s.hits, s.damage, s.meters, s.xp]
                .into_iter()
                .flatten()
                .any(|n| n > 10_000_000)
        {
            return Err(StatusCode::BAD_REQUEST);
        }
    }
    Ok((id, map, mode))
}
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
    s.xp = s.xp.filter(|&n| n <= 999999);
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Version {
    version: u32,
}

mod core;
mod gate;
pub(crate) use core::{
    router, run_anchor_init, run_clean_export, run_erase_apply, run_erase_begin, run_erase_hold,
    run_erase_indeterminate, run_export, run_import_receipt, run_init, run_keygen, run_maintenance,
    run_offhost_sign, run_owner_protection_check, run_privacy_case_status, run_privacy_issue,
    run_restore, run_restore_gc, run_retention_only, run_status, run_vault_gc, run_vault_incoming,
    run_vault_init,
};
