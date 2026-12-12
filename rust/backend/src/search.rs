//! Public nickname directory lookup; no profile fetches or writes.
#[path = "../../shared/nickname_index.rs"]
mod nickname_index;
use crate::{arena, config, http};
use axum::{
    Json, Router,
    extract::{RawQuery, State},
    http::{HeaderMap, HeaderValue, StatusCode},
    response::{IntoResponse, Response},
    routing::{any, get},
};
use rusqlite::{Connection, OpenFlags};
use serde::Serialize;
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    env,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::sync::Semaphore;

const MODES: [&str; 4] = ["regular", "pve", "arena", "seasonal"];
struct Service {
    config: config::Config,
    trusted_header: String,
    limiter: Mutex<arena::Limiter>,
    reads: Arc<Semaphore>,
    idle: Mutex<Vec<Readers>>,
}
pub fn router(config: config::Config) -> Router {
    Router::new()
        .route(
            "/api/player/search",
            get(search)
                .options(http::options)
                .fallback(http::method_not_allowed),
        )
        .route("/api/player/search/", any(http::trailing))
        .with_state(Arc::new(Service {
            config,
            trusted_header: config::trusted_ip_header(
                env::var("TRUSTED_IP_HEADER").ok().as_deref(),
            ),
            limiter: Mutex::default(),
            reads: Arc::new(Semaphore::new(4)),
            idle: Mutex::default(),
        }))
}
fn parse(raw: &str) -> Option<(String, String)> {
    let (mut name, mut mode) = (None, None);
    for (key, value) in url::form_urlencoded::parse(raw.as_bytes()) {
        match key.as_ref() {
            "name" if name.is_none() => name = Some(config::trim(&value).to_owned()),
            "mode" if mode.is_none() => mode = Some(value.into_owned()),
            "name" | "mode" => return None,
            _ => {}
        }
    }
    let name = name?;
    let mode = mode.unwrap_or_else(|| "all".into());
    ((mode == "all" || MODES.contains(&mode.as_str()))
        && (1..=15).contains(&name.len())
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-')))
    .then_some((name.to_ascii_lowercase(), mode))
}

async fn search(
    State(service): State<Arc<Service>>,
    RawQuery(raw): RawQuery,
    headers: HeaderMap,
) -> Response {
    let start = Instant::now();
    let now = crate::now_ms();
    let parsed = parse(raw.as_deref().unwrap_or(""));
    let respond = |status: StatusCode, body: Value, outcome: &str| {
        let elapsed = start.elapsed().as_millis() as u64;
        let mut event = json!({"event":"request_timing_v1","at":crate::now_ms(),"entry":"api","operation":"player_search","outcome":outcome,"status":status.as_u16(),"total_ms":elapsed});
        if let Some((_, mode)) = &parsed
            && mode != "all"
        {
            event["mode"] = json!(mode);
        }
        if status.is_success() {
            event["source"] = json!("index");
        }
        if elapsed >= 1000 {
            event["slow"] = json!(true);
        }
        crate::log_json(&event);
        let mut response = (status, Json(body)).into_response();
        response
            .headers_mut()
            .insert("cache-control", HeaderValue::from_static("no-store"));
        response.headers_mut().insert(
            "server-timing",
            HeaderValue::from_str(&format!("total;dur={elapsed}")).unwrap(),
        );
        response
    };
    let ip = headers
        .get(&service.trusted_header)
        .and_then(|v| v.to_str().ok())
        .map(config::trim)
        .filter(|v| !v.is_empty() && v.len() <= 128)
        .unwrap_or("unknown");
    if !service.limiter.lock().unwrap().allow_max(ip, now, 120) {
        return respond(
            StatusCode::TOO_MANY_REQUESTS,
            json!({"error":"Rate limit exceeded"}),
            "rate_limited",
        );
    }
    let Some((query, mode)) = &parsed else {
        return respond(
            StatusCode::BAD_REQUEST,
            json!({"error":"Invalid nickname. Use alphanumeric characters, dashes, or underscores (1-15 chars)."}),
            "invalid",
        );
    };
    let unavailable = || {
        respond(
            StatusCode::SERVICE_UNAVAILABLE,
            json!({"error":"Player nickname index is not ready"}),
            "unavailable",
        )
    };
    let cycle = service
        .config
        .cycle
        .clone()
        .filter(|id| service.config.ready(id, now));
    if mode == "seasonal" && cycle.is_none() {
        return unavailable();
    }
    let Ok(Ok(permit)) = tokio::time::timeout(
        Duration::from_millis(250),
        service.reads.clone().acquire_owned(),
    )
    .await
    else {
        return unavailable();
    };
    let (query, mode) = (query.clone(), mode.clone());
    let pool = service.clone();
    match tokio::task::spawn_blocking(move || {
        let _permit = permit;
        // The permit bounds both in-flight and idle reader pairs to four.
        // Never hold the pool lock during SQL or cache results between searches.
        let mut readers = pool.idle.lock().unwrap().pop().unwrap_or_default();
        let results = lookup(&mut readers, &query, &mode, cycle.as_deref())?;
        pool.idle.lock().unwrap().push(readers);
        Some(results)
    })
    .await
    {
        Ok(Some(players)) => respond(
            StatusCode::OK,
            json!(players),
            if players.is_empty() {
                "not_found"
            } else {
                "success"
            },
        ),
        Ok(None) => unavailable(),
        Err(_) => respond(
            StatusCode::BAD_GATEWAY,
            json!({"error":"Failed to search players"}),
            "error",
        ),
    }
}

#[derive(Default)]
struct Readers {
    players: Option<Connection>,
    seasonal: Option<Connection>,
}
fn open<'a>(
    slot: &'a mut Option<Connection>,
    keys: &[&str],
    default: &str,
) -> Option<&'a Connection> {
    // Don't retain a replaced database across restores. Reopen on platforms
    // without SQLITE_FCNTL_HAS_MOVED or if the VFS can't answer.
    #[cfg(unix)]
    if let Some(db) = slot.as_ref() {
        let mut moved = 1;
        if db
            .file_control(
                rusqlite::DEFAULT_NAME,
                rusqlite::FileControl::HasMoved(&mut moved),
            )
            .is_ok()
            && moved == 0
        {
            return slot.as_ref();
        }
    }
    let path = keys
        .iter()
        .find_map(|k| env::var_os(k).filter(|v| !v.is_empty()))
        .unwrap_or_else(|| default.into());
    let db = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .ok()?;
    db.busy_timeout(Duration::from_millis(100)).ok()?;
    *slot = Some(db);
    slot.as_ref()
}
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Profile {
    mode: &'static str,
    cycle_id: String,
    name: String,
    updated_at: Value,
    #[serde(skip)]
    key: (bool, Vec<u8>, usize),
}
#[derive(Serialize)]
struct Player {
    aid: i64,
    name: String,
    profiles: Vec<Profile>,
}
// The index sync and search contract use [a-zA-Z0-9_-]. For this alphabet
// Node's localeCompare orders '_' before '-', then digits, then letters.
fn sort_key(name: &str, query: &str, index: usize) -> (bool, Vec<u8>, usize) {
    let name = config::trim(name).to_ascii_lowercase();
    (
        name != query,
        name.bytes()
            .map(|b| if b == b'_' { 0 } else { b })
            .collect(),
        index,
    )
}
fn lookup(
    readers: &mut Readers,
    query: &str,
    mode: &str,
    cycle: Option<&str>,
) -> Option<Vec<Player>> {
    let players = if mode != "seasonal" {
        Some(open(
            &mut readers.players,
            &["SQLITE_PATH"],
            "/data/players.db",
        )?)
    } else {
        None
    };
    let seasonal = if matches!(mode, "seasonal" | "all") && cycle.is_some() {
        Some(open(
            &mut readers.seasonal,
            &["PROGRESSION_SQLITE_PATH", "PROGRESSION_DB_PATH"],
            "/data/progression.db",
        )?)
    } else {
        None
    };
    let mut indexes = Vec::new();
    for (index, current) in MODES.into_iter().enumerate() {
        if mode != "all" && mode != current {
            continue;
        }
        let (db, id) = if current == "seasonal" {
            let Some(cycle) = cycle else {
                continue;
            };
            (seasonal?, cycle)
        } else {
            (players?, "persistent")
        };
        indexes.push((index, current, db, id));
    }
    let group = |arg: Value| -> Option<Vec<Player>> {
        let mut grouped: HashMap<i64, Vec<Profile>> = HashMap::new();
        for &(index, current, db, id) in &indexes {
            let args = if current == "seasonal" {
                vec![json!(id), arg.clone()]
            } else {
                vec![arg.clone()]
            };
            let rows = nickname_index::read(db, current, &args).ok()?;
            for row in rows.as_array()? {
                let aid = row["aid"].as_i64()?;
                let name = row["name"].as_str()?;
                grouped.entry(aid).or_default().push(Profile {
                    mode: current,
                    cycle_id: id.to_owned(),
                    name: name.to_owned(),
                    updated_at: row["updatedAt"].clone(),
                    key: sort_key(name, query, index),
                });
            }
        }
        let mut results = Vec::with_capacity(grouped.len());
        for (aid, mut profiles) in grouped {
            profiles.sort_by(|a, b| a.key.cmp(&b.key));
            results.push(Player {
                aid,
                name: profiles[0].name.clone(),
                profiles,
            });
        }
        // Mode is a profile tie breaker, never an account tie breaker.
        results.sort_by(|a, b| {
            let (ak, bk) = (&a.profiles[0].key, &b.profiles[0].key);
            (ak.0, &ak.1, a.aid).cmp(&(bk.0, &bk.1, b.aid))
        });
        results.truncate(12);
        Some(results)
    };
    let matches = group(json!(query))?;
    if matches.is_empty() {
        return Some(matches);
    }
    // A newer profile may have a completely different nickname.
    group(json!(matches.iter().map(|p| p.aid).collect::<Vec<_>>()))
}
