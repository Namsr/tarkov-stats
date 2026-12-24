//! Observed nicknames only. Preserve names that are about to leave a rotating
//! directory and read old snapshots lazily; no mass backfill or upstream calls.
use crate::{arena::Limiter, config, http, tracked_pve_http::configured_path};
use axum::{
    Json, Router,
    extract::{RawQuery, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{any, get},
};
use rusqlite::{Connection, OpenFlags, OptionalExtension, params};
use serde::Serialize;
use std::{
    collections::HashMap,
    env,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::Semaphore;

const SCHEMA: &str = "CREATE TABLE IF NOT EXISTS nickname_history (
    mode TEXT NOT NULL, cycle_id TEXT NOT NULL, aid INTEGER NOT NULL,
    nickname TEXT NOT NULL, observed_at INTEGER NOT NULL,
    PRIMARY KEY (mode,cycle_id,aid,nickname)
) WITHOUT ROWID";
const PERSISTENT: &str = "persistent";
const MAX_NAMES: usize = 512;

fn relation_exists(db: &Connection, relation: &str) -> rusqlite::Result<bool> {
    db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name=?1 AND type IN ('table','view'))",
        [relation],
        |r| r.get(0),
    )
}
fn valid_name(name: &str) -> bool {
    // The profile parsers use this exact sentinel for absent names. Do not
    // manufacture this alias out of incomplete profiles or repaired indexes.
    config::trim(name) != "Unknown"
        && (1..=128).contains(&name.len())
        && !config::trim(name).is_empty()
        && !name.chars().any(char::is_control)
}
fn remember(
    db: &Connection,
    mode: &str,
    cycle: &str,
    aid: i64,
    old: &str,
    seen: i64,
) -> rusqlite::Result<()> {
    if !valid_name(old) || seen <= 0 {
        return Ok(());
    }
    db.execute_batch(SCHEMA)?;
    db.execute("INSERT INTO nickname_history(mode,cycle_id,aid,nickname,observed_at) VALUES(?1,?2,?3,?4,?5)
      ON CONFLICT(mode,cycle_id,aid,nickname) DO UPDATE SET observed_at=MAX(nickname_history.observed_at,excluded.observed_at)", params![mode,cycle,aid,old,seen])?;
    Ok(())
}

/// Before overwriting a single index entry, retain the previous known name.
/// The identity columns are selected from a closed set, never request input.
pub(crate) fn retain_index_name(
    db: &Connection,
    table: &str,
    mode: &str,
    cycle: &str,
    aid: i64,
    new_name: &str,
) -> rusqlite::Result<()> {
    let (filter, scope) = match mode {
        "regular" => ("?2 IS NOT NULL", PERSISTENT),
        "seasonal" => ("cycle_id=?2", cycle),
        _ => ("mode=?2", mode),
    };
    let old = db
        .query_row(
            &format!("SELECT nickname,synced_at FROM {table} WHERE aid=?1 AND {filter}"),
            params![aid, scope],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)),
        )
        .optional()?;
    if let Some((name, at)) = old.filter(|(name, _)| name != new_name) {
        remember(db, mode, cycle, aid, &name, at)?;
    }
    Ok(())
}

/// Archive only names about to disappear from the two-generation index. An
/// unchanged name remains available in the active directory, so no baseline
/// copy of millions of rows is necessary. Runs inside the existing swap tx.
pub(crate) fn retain_previous(
    db: &Connection,
    active: &str,
    previous: &str,
    mode: &str,
    cycle: &str,
) -> rusqlite::Result<()> {
    if !relation_exists(db, previous)? {
        return Ok(());
    }
    let (filter, identity, scope) = match mode {
        "regular" => ("?3 IS NOT NULL", "a.aid=p.aid", PERSISTENT),
        "seasonal" => (
            "p.cycle_id=?3",
            "a.cycle_id=p.cycle_id AND a.aid=p.aid",
            cycle,
        ),
        _ => ("p.mode=?3", "a.mode=p.mode AND a.aid=p.aid", mode),
    };
    db.execute_batch(SCHEMA)?;
    // A PK lookup per outgoing row, no sorting, no writes for unchanged rows.
    db.execute(&format!("INSERT INTO nickname_history(mode,cycle_id,aid,nickname,observed_at)
      SELECT ?1,?2,p.aid,p.nickname,p.synced_at FROM {previous} p
      WHERE {filter} AND p.synced_at>0 AND p.nickname<>'Unknown' AND length(p.nickname) BETWEEN 1 AND 128
        AND NOT EXISTS(SELECT 1 FROM {active} a WHERE {identity} AND a.nickname=p.nickname COLLATE BINARY)
      ON CONFLICT(mode,cycle_id,aid,nickname) DO UPDATE SET observed_at=MAX(nickname_history.observed_at,excluded.observed_at)"),params![mode,cycle,scope])?;
    Ok(())
}

/// A profile may have a different previously saved name than its search
/// directory. Keep it as evidence too when an accepted publication replaces it.
pub(crate) fn previous_profile(
    db: &Connection,
    mode: &str,
    cycle: &str,
    aid: i64,
) -> rusqlite::Result<Option<(String, i64)>> {
    let relation = match mode {
        "regular" => "players",
        "seasonal" => "player_profiles",
        _ => "mode_players",
    };
    if !relation_exists(db, relation)? {
        return Ok(None);
    }
    let (sql, scope) = match mode {
        "regular" => (
            "SELECT nickname,fetched_at FROM players WHERE aid=?1 AND ?2 IS NOT NULL",
            PERSISTENT,
        ),
        "seasonal" => (
            "SELECT nickname,last_seen_at FROM player_profiles WHERE aid=?1 AND cycle_id=?2 AND mode='seasonal'",
            cycle,
        ),
        _ => (
            "SELECT nickname,fetched_at FROM mode_players WHERE aid=?1 AND mode=?2",
            mode,
        ),
    };
    Ok(db
        .query_row(sql, params![aid, scope], |r| {
            Ok((r.get::<_, Option<String>>(0)?, r.get::<_, Option<i64>>(1)?))
        })
        .optional()?
        .and_then(|(name, at)| name.zip(at)))
}
pub(crate) fn retain_profile_name(
    db: &Connection,
    mode: &str,
    cycle: &str,
    aid: i64,
    old: Option<(String, i64)>,
    new_name: &str,
) -> rusqlite::Result<()> {
    if let Some((name, at)) = old.filter(|(name, _)| name != new_name) {
        remember(db, mode, cycle, aid, &name, at)?;
    }
    Ok(())
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
struct History {
    names: Vec<String>,
    truncated: bool,
}
fn open_read(path: &Path) -> rusqlite::Result<Connection> {
    let db = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    db.busy_timeout(Duration::from_millis(250))?;
    Ok(db)
}
fn excluded(db: &Connection, aid: i64) -> rusqlite::Result<bool> {
    db.query_row(
        "SELECT EXISTS(SELECT 1 FROM excluded_players WHERE aid=?1)",
        [aid],
        |r| r.get(0),
    )
}
fn collect(
    db: &Connection,
    relation: &str,
    sql: &str,
    args: &[&dyn rusqlite::ToSql],
    names: &mut HashMap<String, i64>,
) -> rusqlite::Result<()> {
    if !relation_exists(db, relation)? {
        return Ok(());
    }
    let mut stmt = db.prepare(sql)?;
    let rows = stmt.query_map(args, |r| {
        Ok((r.get::<_, Option<String>>(0)?, r.get::<_, Option<i64>>(1)?))
    })?;
    for row in rows {
        if let (Some(name), Some(at)) = row?
            && valid_name(&name)
            && at > 0
        {
            names
                .entry(config::trim(&name).to_owned())
                .and_modify(|previous| *previous = (*previous).max(at))
                .or_insert(at);
        }
    }
    Ok(())
}
fn read_history(
    players: &Path,
    progression: &Path,
    mode: &str,
    cycle: &str,
    aid: i64,
) -> rusqlite::Result<History> {
    let players_db = open_read(players)?;
    let progression_db = if mode == "arena" && !progression.exists() {
        None
    } else {
        Some(open_read(progression)?)
    };
    // Pin each read to the same SQLite snapshot, so the index cannot rotate
    // between reading the archive and its two live generations.
    let db = players_db.unchecked_transaction()?;
    let history = progression_db
        .as_ref()
        .map(Connection::unchecked_transaction)
        .transpose()?;
    if excluded(&db, aid)?
        || history
            .as_ref()
            .map(|h| excluded(h, aid))
            .transpose()?
            .unwrap_or(false)
    {
        return Ok(History {
            names: vec![],
            truncated: false,
        });
    }
    let mut result = HashMap::new();
    let scope_db: &Connection = if mode == "seasonal" {
        history.as_ref().expect("seasonal history")
    } else {
        &db
    };
    collect(
        scope_db,
        "nickname_history",
        "SELECT nickname, observed_at FROM nickname_history WHERE mode=?1 AND cycle_id=?2 AND aid=?3",
        &[&mode, &cycle, &aid],
        &mut result,
    )?;
    let base = match mode {
        "regular" => "player_index",
        "pve" => "pve_player_index",
        "arena" => "arena_player_index",
        _ => "seasonal_player_index",
    };
    for table in [base.to_owned(), format!("{base}_previous")] {
        let (filter, scope) = match mode {
            "regular" => ("?2 IS NOT NULL", PERSISTENT),
            "seasonal" => ("cycle_id=?2", cycle),
            _ => ("mode=?2", mode),
        };
        collect(
            scope_db,
            &table,
            &format!("SELECT nickname,synced_at FROM {table} WHERE aid=?1 AND {filter}"),
            &[&aid, &scope],
            &mut result,
        )?;
    }
    if let Some((name, at)) = previous_profile(scope_db, mode, cycle, aid)?
        && valid_name(&name)
        && at > 0
    {
        result
            .entry(config::trim(&name).to_owned())
            .and_modify(|previous| *previous = (*previous).max(at))
            .or_insert(at);
    }
    if let Some(history) = history {
        // The earlier one-pass Seasonal modifier archive also recorded real
        // nicknames. It predates nickname history, and some older compatible
        // schemas have only perk IDs. Use it when both fields exist, in the
        // same read snapshot and through the archive's (cycle_id, aid) key.
        if mode == "seasonal"
            && history.query_row(
                "SELECT COUNT(*)=2 FROM pragma_table_info('seasonal_profile_observations') WHERE name IN ('nickname','observed_at')",
                [],
                |r| r.get::<_, bool>(0),
            )?
        {
            collect(
                &history,
                "seasonal_profile_observations",
                "SELECT nickname,observed_at FROM seasonal_profile_observations WHERE cycle_id=?1 AND aid=?2",
                &[&cycle, &aid],
                &mut result,
            )?;
        }
        collect(
            &history,
            "progression_snapshots",
            "SELECT nickname, MAX(captured_at) FROM progression_snapshots WHERE mode=?1 AND cycle_id=?2 AND aid=?3 AND nickname IS NOT NULL GROUP BY nickname COLLATE BINARY",
            &[&mode, &cycle, &aid],
            &mut result,
        )?;
    }
    let mut rows = result.into_iter().collect::<Vec<_>>();
    rows.sort_unstable_by(|(a, at), (b, bt)| bt.cmp(at).then_with(|| a.cmp(b)));
    let truncated = rows.len() > MAX_NAMES;
    Ok(History {
        names: rows
            .into_iter()
            .take(MAX_NAMES)
            .map(|(name, _)| name)
            .collect(),
        truncated,
    })
}

struct Service {
    cfg: config::Config,
    players: PathBuf,
    progression: PathBuf,
    trusted_header: String,
    limiter: Mutex<Limiter>,
    slots: Arc<Semaphore>,
}
async fn handler(
    State(service): State<Arc<Service>>,
    RawQuery(raw): RawQuery,
    headers: HeaderMap,
) -> Response {
    let q = config::query(raw.as_deref().unwrap_or_default());
    let Some(aid) = q.get("aid").and_then(|v| config::player_id(v)) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let Some(mode) = q
        .get("mode")
        .filter(|v| matches!(v.as_str(), "regular" | "pve" | "arena" | "seasonal"))
    else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let cycle = if mode == "seasonal" {
        let Some(cycle) = q.get("cycle").and_then(|v| config::canonical_cycle(v)) else {
            return StatusCode::BAD_REQUEST.into_response();
        };
        if cycle == PERSISTENT {
            return StatusCode::BAD_REQUEST.into_response();
        }
        if !service.cfg.ready(&cycle, crate::now_ms()) {
            return StatusCode::NOT_FOUND.into_response();
        }
        cycle
    } else {
        if q.get("cycle").is_some_and(|v| v != PERSISTENT) {
            return StatusCode::BAD_REQUEST.into_response();
        }
        PERSISTENT.to_owned()
    };
    let ip = headers
        .get(&service.trusted_header)
        .and_then(|v| v.to_str().ok())
        .map(config::trim)
        .filter(|ip| !ip.is_empty() && ip.len() <= 128)
        .unwrap_or("unknown");
    if !service
        .limiter
        .lock()
        .unwrap()
        .allow_max(ip, crate::now_ms(), 30)
    {
        return StatusCode::TOO_MANY_REQUESTS.into_response();
    }
    let Ok(slot) = Arc::clone(&service.slots).try_acquire_owned() else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    let mode = mode.to_owned();
    match tokio::task::spawn_blocking(move || {
        let _slot = slot;
        read_history(&service.players, &service.progression, &mode, &cycle, aid)
    })
    .await
    {
        Ok(Ok(history)) => ([("cache-control", "no-store")], Json(history)).into_response(),
        _ => StatusCode::SERVICE_UNAVAILABLE.into_response(),
    }
}
pub(crate) fn router() -> Router {
    Router::new()
        .route(
            "/api/player/nickname-history",
            get(handler)
                .options(http::options)
                .fallback(http::method_not_allowed),
        )
        .route("/api/player/nickname-history/", any(http::trailing))
        .with_state(Arc::new(Service {
            cfg: config::Config::from_env(),
            players: configured_path(&["SQLITE_PATH"], "/data/players.db"),
            progression: configured_path(
                &["PROGRESSION_SQLITE_PATH", "PROGRESSION_DB_PATH"],
                "/data/progression.db",
            ),
            trusted_header: config::trusted_ip_header(
                env::var("TRUSTED_IP_HEADER").ok().as_deref(),
            ),
            limiter: Mutex::default(),
            slots: Arc::new(Semaphore::new(4)),
        }))
}
