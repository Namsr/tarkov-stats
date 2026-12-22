//! Cheap control-plane reads. Report committed data separately from attempts;
//! this endpoint cannot infer systemd state or that a whole Night completed.
use crate::{
    admin_access::{AdminAuth, respond},
    config::{self, Config},
    http,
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
    env,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use tokio::sync::Semaphore;

const PATH: &str = "/api/admin/data-freshness";
const EXPECTED_DAILY_MS: i64 = 26 * 60 * 60_000;
const ARENA_MODES: [&str; 5] = [
    "blastGang",
    "teamFight",
    "lastHero",
    "checkpoint",
    "shootOutDuo",
];

struct View {
    auth: AdminAuth,
    permits: Arc<Semaphore>,
    players: PathBuf,
    progression: PathBuf,
    leaderboards: PathBuf,
    active_cycle: Option<String>,
    arena_season: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Row {
    dataset: &'static str,
    mode: &'static str,
    scope: Option<String>,
    state: &'static str,
    published_at: Option<i64>,
    last_checked_at: Option<i64>,
}

#[derive(Default)]
struct Observed {
    published: Option<i64>,
    last_checked: Option<i64>,
    failure: bool,
    incomplete: bool,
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
    table: &'static str,
    cycle: Option<&str>,
    now: i64,
) -> rusqlite::Result<Observed> {
    // All table names come from a fixed list. Indexed key lookups; no index scans.
    let filter = if cycle.is_some() {
        " AND cycle_id=?1"
    } else {
        ""
    };
    let sql =
        format!("SELECT key,value FROM {table} WHERE key IN ('synced_at','last_poll_at'){filter}");
    let mut statement = db.prepare(&sql)?;
    let mut rows = if let Some(cycle) = cycle {
        statement.query([cycle])?
    } else {
        statement.query([])?
    };
    let mut data = Observed::default();
    while let Some(row) = rows.next()? {
        let at = timestamp(row.get_ref(1)?, now);
        match row.get_ref(0)? {
            ValueRef::Text(b"synced_at") => data.published = at,
            ValueRef::Text(b"last_poll_at") => data.last_checked = at,
            _ => {}
        }
    }
    // A successful HTTP 304 poll doesn't advance the published index.
    data.last_checked = data.last_checked.max(data.published);
    Ok(data)
}

fn observed_rank(db: &Connection, scope: &str, now: i64) -> rusqlite::Result<Observed> {
    db.query_row(
        "SELECT g.generated_at,s.last_started_at,s.last_completed_at,s.last_error IS NOT NULL
           FROM (SELECT ?1 AS scope) q
           LEFT JOIN leaderboard_current c ON c.scope=q.scope
           LEFT JOIN leaderboard_generations g ON g.scope=c.scope
             AND g.generation=c.generation AND g.generated_at=c.generated_at
           LEFT JOIN leaderboard_state s ON s.scope=q.scope",
        [scope],
        |r| {
            let published = timestamp(r.get_ref(0)?, now);
            let started = timestamp(r.get_ref(1)?, now);
            let completed = timestamp(r.get_ref(2)?, now);
            Ok(Observed {
                published,
                last_checked: completed.max(published),
                failure: r.get(3)?,
                incomplete: started.is_some_and(|at| at > completed.unwrap_or(0)),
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
        "SELECT c.generated_at FROM progression_population_current c
         JOIN progression_population_generations g ON g.mode=c.mode AND g.cycle_id=c.cycle_id
           AND g.generation=c.generation AND g.generated_at=c.generated_at
         WHERE c.mode=?1 AND c.cycle_id=?2",
        [mode, cycle],
        |row| {
            Ok(Observed {
                published: timestamp(row.get_ref(0)?, now),
                ..Observed::default()
            })
        },
    )
    .optional()
    .map(Option::unwrap_or_default)
}

fn status(
    dataset: &'static str,
    mode: &'static str,
    scope: Option<String>,
    result: rusqlite::Result<Observed>,
    now: i64,
) -> Row {
    let (state, data) = match result {
        Err(_) => ("unknown", Observed::default()),
        Ok(data) => {
            let state = if data.failure {
                "error"
            } else if data.incomplete {
                "incomplete"
            } else if data.published.is_none() {
                "missing"
            } else {
                let fresh_at = if dataset == "index" {
                    data.last_checked.or(data.published)
                } else {
                    data.published
                };
                if now.saturating_sub(fresh_at.unwrap_or(now)) > EXPECTED_DAILY_MS {
                    "stale"
                } else {
                    "current"
                }
            };
            (state, data)
        }
    };
    Row {
        dataset,
        mode,
        scope,
        state,
        published_at: data.published,
        last_checked_at: data.last_checked,
    }
}

fn read(view: &View, now: i64) -> Vec<Row> {
    let players = open(&view.players).ok();
    let progression = open(&view.progression).ok();
    let leaderboards = open(&view.leaderboards).ok();
    let absent = || rusqlite::Error::QueryReturnedNoRows;
    let mut rows = Vec::new();
    for (mode, table) in [
        ("regular", "player_index_meta"),
        ("pve", "pve_player_index_meta"),
        ("arena", "arena_player_index_meta"),
    ] {
        rows.push(status(
            "index",
            mode,
            None,
            players
                .as_ref()
                .ok_or_else(absent)
                .and_then(|db| observed_index(db, table, None, now)),
            now,
        ));
    }
    if let Some(cycle) = &view.active_cycle {
        rows.push(status(
            "index",
            "seasonal",
            None,
            progression
                .as_ref()
                .ok_or_else(absent)
                .and_then(|db| observed_index(db, "seasonal_player_index_meta", Some(cycle), now)),
            now,
        ));
    }
    // Copy only the configured Night period, not an earlier before-PvE
    // publication or a retired Blast Gang ARP season.
    let mut rank = |mode, label: Option<String>, key: &str| {
        rows.push(status(
            "leaderboard",
            mode,
            label,
            leaderboards
                .as_ref()
                .ok_or_else(absent)
                .and_then(|db| observed_rank(db, key, now)),
            now,
        ));
    };
    rank("regular", None, "regular");
    rank("pve", None, "pve");
    for mode in ARENA_MODES {
        let key = if mode == "blastGang" {
            format!("arena:{mode}:{}:after-pve", view.arena_season)
        } else {
            format!("arena:{mode}:after-pve")
        };
        rank("arena", Some(mode.into()), &key);
    }
    if let Some(cycle) = &view.active_cycle {
        rank("seasonal", None, &format!("seasonal:{cycle}"));
    }
    for (mode, cycle) in [
        ("regular", Some("persistent")),
        ("pve", Some("persistent")),
        ("seasonal", view.active_cycle.as_deref()),
    ] {
        if let Some(cycle) = cycle {
            rows.push(status(
                "progression",
                mode,
                None,
                progression
                    .as_ref()
                    .ok_or_else(absent)
                    .and_then(|db| observed_progression(db, mode, cycle, now)),
                now,
            ));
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
    let arena_season = env::var("LEADERBOARD_ARP_SEASON_ID")
        .ok()
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| "initial".into());
    let view = Arc::new(View {
        auth: AdminAuth::new(),
        permits: Arc::new(Semaphore::new(2)),
        players: configured_path(&["SQLITE_PATH"], "/data/players.db"),
        progression: configured_path(
            &["PROGRESSION_SQLITE_PATH", "PROGRESSION_DB_PATH"],
            "/data/progression.db",
        ),
        leaderboards: configured_path(&["LEADERBOARD_SQLITE_PATH"], "/data/leaderboards.db"),
        active_cycle: config.leaderboard_cycle().map(str::to_owned),
        arena_season: config::trim(&arena_season).to_owned(),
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
