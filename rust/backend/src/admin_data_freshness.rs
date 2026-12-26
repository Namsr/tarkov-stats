//! Cheap control-plane reads. Report committed data separately from attempts;
//! this endpoint cannot infer systemd state or that a whole Night completed.
use crate::{
    admin_access::{AdminAuth, respond},
    config::Config,
    http,
    leaderboard::{arena_boards, configured_arp_season},
    tracked_pve_http::configured_path,
};
use axum::{
    Router,
    extract::State,
    http::{HeaderMap, StatusCode},
    response::Response,
    routing::{any, get},
};
use rusqlite::{Connection, OpenFlags, OptionalExtension, types::ValueRef};
use serde::Serialize;
use serde_json::json;
use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use tokio::sync::Semaphore;

const PATH: &str = "/api/admin/data-freshness";
const RECENT_WINDOW_MS: i64 = 26 * 60 * 60_000;

struct View {
    auth: AdminAuth,
    permits: Arc<Semaphore>,
    players: PathBuf,
    progression: PathBuf,
    leaderboards: PathBuf,
    seasonal: Config,
    arena_season: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Row {
    dataset: &'static str,
    mode: &'static str,
    scope: Option<&'static str>,
    period: Option<&'static str>,
    cycle_id: Option<String>,
    state: &'static str,
    attempt: Option<&'static str>,
    published_at: Option<i64>,
    last_checked_at: Option<i64>,
}

#[derive(Default)]
struct Observed {
    published: Option<i64>,
    last_checked: Option<i64>,
    has_pointer: bool,
    attempt: Option<&'static str>,
}

fn open(path: &Path) -> rusqlite::Result<Connection> {
    let db = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    db.busy_timeout(Duration::from_millis(100))?;
    Ok(db)
}

fn timestamp(value: ValueRef<'_>, now: i64) -> Option<i64> {
    let n = match value {
        ValueRef::Integer(n) => Some(n),
        ValueRef::Text(s) => std::str::from_utf8(s).ok()?.parse().ok(),
        _ => None,
    }?;
    (n > 0 && n <= now).then_some(n)
}

fn observed_index(
    db: &Connection,
    mode: &'static str,
    base: &'static str,
    cycle: Option<&str>,
    now: i64,
) -> rusqlite::Result<Observed> {
    // All identifiers are internal constants. Check both the publication metadata
    // and presence of a row in the same scope and SQLite snapshot; never count a directory.
    let (meta_filter, row_filter, arg) = match (mode, cycle) {
        ("seasonal", Some(c)) => (" AND cycle_id=?1", " WHERE cycle_id=?1", Some(c)),
        ("pve" | "arena", _) => ("", " WHERE mode=?1", Some(mode)),
        _ => ("", "", None),
    };
    let sql = format!(
        "SELECT key,value,EXISTS(SELECT 1 FROM {base}{row_filter})
        FROM {base}_meta WHERE key IN ('synced_at','last_poll_at','last_status'){meta_filter}"
    );
    let mut statement = db.prepare(&sql)?;
    let mut rows = statement.query(rusqlite::params_from_iter(arg))?;
    let mut data = Observed::default();
    while let Some(row) = rows.next()? {
        let at = timestamp(row.get_ref(1)?, now);
        match row.get_ref(0)? {
            ValueRef::Text(b"synced_at") => {
                let has_data: bool = row.get(2)?;
                data.has_pointer = true;
                data.published = at.filter(|_| has_data);
            }
            ValueRef::Text(b"last_poll_at") => data.last_checked = at,
            ValueRef::Text(b"last_status") => {
                data.attempt = match row.get_ref(1)? {
                    ValueRef::Text(b"unchanged") => Some("unchanged"),
                    ValueRef::Text(b"updated") => Some("updated"),
                    _ => None,
                }
            }
            _ => {}
        }
    }
    // Do not infer poll activity from publication or associate an undated status with a poll.
    if data.last_checked.is_none() {
        data.attempt = None;
    }
    Ok(data)
}

fn observed_rank(db: &Connection, scope: &str, now: i64) -> rusqlite::Result<Observed> {
    db.query_row(
        "SELECT g.generated_at,s.last_started_at,s.last_completed_at,s.last_error IS NOT NULL, c.scope IS NOT NULL
           FROM (SELECT ?1 AS scope) q
           LEFT JOIN leaderboard_current c ON c.scope=q.scope
           LEFT JOIN leaderboard_generations g ON g.scope=c.scope
             AND g.generation=c.generation AND g.generated_at=c.generated_at
             AND typeof(c.generation)='integer' AND c.generation BETWEEN 1 AND 9007199254740991
             AND typeof(c.generated_at)='integer'
           LEFT JOIN leaderboard_state s ON s.scope=q.scope",
        [scope],
        |r| {
            let published = timestamp(r.get_ref(0)?, now);
            let started = timestamp(r.get_ref(1)?, now);
            let completed = timestamp(r.get_ref(2)?, now);
            Ok(Observed {
                published,
                last_checked: started.max(completed),
                has_pointer: r.get(4)?,
                attempt: if r.get(3)? { Some("errorRecorded") }
                    else if started.is_some_and(|at| Some(at) > completed) { Some("incomplete") }
                    else { completed.map(|_| "completed") },
            })
        },
    )
}

fn observed_progression(
    db: &Connection,
    mode: &str,
    cycle: &str,
    now: i64,
) -> rusqlite::Result<Observed> {
    db.query_row(
        "SELECT g.generated_at FROM progression_population_current c
         LEFT JOIN progression_population_generations g ON g.mode=c.mode AND g.cycle_id=c.cycle_id
           AND g.generation=c.generation AND g.generated_at=c.generated_at
             AND typeof(c.generation)='integer' AND c.generation BETWEEN 1 AND 9007199254740991
             AND typeof(c.generated_at)='integer'
         WHERE c.mode=?1 AND c.cycle_id=?2",
        [mode, cycle],
        |row| {
            Ok(Observed {
                published: timestamp(row.get_ref(0)?, now),
                has_pointer: true,
                ..Observed::default()
            })
        },
    )
    .optional()
    .map(Option::unwrap_or_default)
}

fn read(view: &View, now: i64) -> Vec<Row> {
    let players = open(&view.players);
    let progression = open(&view.progression);
    let leaderboards = open(&view.leaderboards);
    let active = view.seasonal.active_leaderboard_cycle(now);
    let mut rows = Vec::new();
    let mut push = |dataset, mode, scope, period, cycle: Option<&str>, result: Option<Observed>| {
        let state = match &result {
            Some(data)
                if data
                    .published
                    .is_some_and(|at| now - at <= RECENT_WINDOW_MS) =>
            {
                "current"
            }
            Some(data) if data.published.is_some() => "stale",
            Some(data) if !data.has_pointer => "missing",
            _ => "unknown",
        };
        let data = result.unwrap_or_default();
        rows.push(Row {
            dataset,
            mode,
            scope,
            period,
            cycle_id: cycle.map(str::to_owned),
            state,
            attempt: data.attempt,
            published_at: data.published,
            last_checked_at: data.last_checked,
        });
    };
    for (mode, base, db, cycle) in [
        ("regular", "player_index", &players, None),
        ("pve", "pve_player_index", &players, None),
        ("arena", "arena_player_index", &players, None),
        ("seasonal", "seasonal_player_index", &progression, active),
    ] {
        if mode != "seasonal" || cycle.is_some() {
            push(
                "index",
                mode,
                None,
                None,
                cycle,
                db.as_ref()
                    .ok()
                    .and_then(|db| observed_index(db, mode, base, cycle, now).ok()),
            );
        }
    }
    let mut rank = |mode, scope, period, cycle: Option<&str>, key: &str| {
        push(
            "leaderboard",
            mode,
            scope,
            period,
            cycle,
            leaderboards
                .as_ref()
                .ok()
                .and_then(|db| observed_rank(db, key, now).ok()),
        );
    };
    rank("regular", None, None, None, "regular");
    rank("pve", None, None, None, "pve");
    for (mode, period, key) in arena_boards(&view.arena_season) {
        rank(
            "arena",
            Some(mode),
            Some(period),
            (mode == "blastGang").then_some(view.arena_season.as_str()),
            &key,
        );
    }
    if let Some(cycle) = active {
        rank(
            "seasonal",
            None,
            None,
            Some(cycle),
            &format!("seasonal:{cycle}"),
        );
    }
    for (mode, cycle) in [
        ("regular", Some("persistent")),
        ("pve", Some("persistent")),
        ("seasonal", active),
    ] {
        if let Some(cycle) = cycle {
            push(
                "progression",
                mode,
                None,
                None,
                (mode == "seasonal").then_some(cycle),
                progression
                    .as_ref()
                    .ok()
                    .and_then(|db| observed_progression(db, mode, cycle, now).ok()),
            );
        }
    }
    rows
}

async fn get_view(State(view): State<Arc<View>>, headers: HeaderMap) -> Response {
    let now = crate::now_ms();
    if let Err(status) = view.auth.require(&headers, now) {
        return respond(status, json!({"error":"admin_access_denied"}));
    }
    let Ok(permit) = view.permits.clone().try_acquire_owned() else {
        return respond(
            StatusCode::SERVICE_UNAVAILABLE,
            json!({"error":"data_freshness_unavailable"}),
        );
    };
    let read = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        read(&view, now)
    });
    match tokio::time::timeout(Duration::from_secs(2), read).await {
        Ok(Ok(rows)) => respond(StatusCode::OK, json!({"checkedAt":now,"rows":rows})),
        _ => respond(
            StatusCode::SERVICE_UNAVAILABLE,
            json!({"error":"data_freshness_unavailable"}),
        ),
    }
}

pub(crate) fn router(config: &Config) -> Router {
    let view = Arc::new(View {
        auth: AdminAuth::new(),
        permits: Arc::new(Semaphore::new(2)),
        players: configured_path(&["SQLITE_PATH"], "/data/players.db"),
        progression: configured_path(
            &["PROGRESSION_SQLITE_PATH", "PROGRESSION_DB_PATH"],
            "/data/progression.db",
        ),
        leaderboards: configured_path(&["LEADERBOARD_SQLITE_PATH"], "/data/leaderboards.db"),
        seasonal: config.clone(),
        arena_season: configured_arp_season(),
    });
    Router::new()
        .route(
            PATH,
            get(get_view)
                .options(http::options)
                .fallback(http::method_not_allowed),
        )
        .route("/api/admin/data-freshness/", any(http::trailing))
        .with_state(view)
}
