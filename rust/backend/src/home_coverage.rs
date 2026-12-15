use crate::{arena, http};
use axum::{
    Json, Router,
    extract::State,
    response::{IntoResponse, Response},
    routing::{any, get},
};
use rusqlite::{Connection, OpenFlags, OptionalExtension, types::ValueRef};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    env,
    path::{Path, PathBuf},
    sync::mpsc,
    thread,
    time::Duration,
};
use tokio::sync::oneshot;

const MAX_SAFE_INTEGER: i64 = 9_007_199_254_740_991;

struct Paths {
    players: PathBuf,
    progression: PathBuf,
    bans: PathBuf,
}

fn path(names: &[&str], default: &str) -> PathBuf {
    names
        .iter()
        .find_map(|name| env::var_os(name).filter(|value| !value.is_empty()))
        .map_or_else(|| PathBuf::from(default), PathBuf::from)
}

fn open(path: &Path) -> Option<Connection> {
    let db = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .ok()?;
    db.busy_timeout(Duration::ZERO).ok()?;
    Some(db)
}

fn string(value: ValueRef<'_>) -> rusqlite::Result<Option<String>> {
    match value {
        ValueRef::Null => Ok(None),
        ValueRef::Integer(number) if !(-MAX_SAFE_INTEGER..=MAX_SAFE_INTEGER).contains(&number) => {
            Err(rusqlite::Error::IntegralValueOutOfRange(0, number))
        }
        ValueRef::Integer(number) => Ok(Some(number.to_string())),
        ValueRef::Real(number) if number == f64::INFINITY => Ok(Some("Infinity".into())),
        ValueRef::Real(number) if number == f64::NEG_INFINITY => Ok(Some("-Infinity".into())),
        ValueRef::Real(number) => Ok(Some(arena::number_key(number))),
        ValueRef::Text(value) => Ok(Some(String::from_utf8_lossy(value).into_owned())),
        ValueRef::Blob(bytes) => Ok(Some(
            bytes
                .iter()
                .map(u8::to_string)
                .collect::<Vec<_>>()
                .join(","),
        )),
    }
}

fn number(value: ValueRef<'_>) -> rusqlite::Result<f64> {
    match value {
        ValueRef::Null => Ok(0.0),
        ValueRef::Integer(number) if (-MAX_SAFE_INTEGER..=MAX_SAFE_INTEGER).contains(&number) => {
            Ok(number as f64)
        }
        ValueRef::Real(number) => Ok(number),
        other => {
            let text = string(other)?.unwrap_or_default();
            Ok(match crate::config::trim(&text) {
                "Infinity" | "+Infinity" => f64::INFINITY,
                "-Infinity" => f64::NEG_INFINITY,
                _ => arena::number(&text).unwrap_or(f64::NAN),
            })
        }
    }
}

fn positive_integer(value: ValueRef<'_>) -> Option<i64> {
    let ValueRef::Text(bytes) = value else {
        return None;
    };
    let number = arena::number(std::str::from_utf8(bytes).ok()?)?;
    (number > 0.0 && number <= MAX_SAFE_INTEGER as f64 && number.fract() == 0.0)
        .then_some(number as i64)
}

fn coverage(players: Option<&Connection>, progression: Option<&Connection>) -> Option<(i64, i64)> {
    let mut total = 0i64;
    let mut synced_at = i64::MAX;
    let sources: [(&Connection, &[&str]); 2] = [
        (
            players?,
            &[
                "player_index_meta",
                "pve_player_index_meta",
                "arena_player_index_meta",
            ],
        ),
        (progression?, &["seasonal_player_index_meta"]),
    ];
    for (db, tables) in sources {
        for table in tables {
            let exists = db
                .query_row(
                    "SELECT 1 FROM sqlite_master WHERE type='table' AND name=?",
                    [table],
                    |_| Ok(()),
                )
                .optional()
                .ok()?;
            if exists.is_none() {
                continue;
            }
            let mut query = db
                .prepare(&format!(
                    "SELECT * FROM {table} WHERE key IN ('row_count','synced_at')"
                ))
                .ok()?;
            let cycle_column = query.column_index("cycle_id").ok();
            let mut rows = query.query([]).ok()?;
            let mut cycles = HashMap::<String, [Option<i64>; 2]>::new();
            while let Some(row) = rows.next().ok()? {
                let cycle = match cycle_column {
                    Some(index) => string(row.get_ref(index).ok()?).ok()?,
                    None => None,
                }
                .unwrap_or_else(|| "persistent".into());
                let index = usize::from(row.get::<_, String>("key").ok()? == "synced_at");
                cycles.entry(cycle).or_default()[index] =
                    positive_integer(row.get_ref("value").ok()?);
            }
            for [count, timestamp] in cycles.into_values() {
                total = total.checked_add(count?)?;
                if total > MAX_SAFE_INTEGER {
                    return None;
                }
                synced_at = synced_at.min(timestamp?);
            }
        }
    }
    (total > 0).then_some((total, synced_at))
}

pub(crate) fn observed_count() -> Option<(PathBuf, i64)> {
    let path = path(
        &["PROGRESSION_SQLITE_PATH", "PROGRESSION_DB_PATH"],
        "/data/progression.db",
    );
    let progression = open(&path)?;
    let players = open(&self::path(&["SQLITE_PATH"], "/data/players.db"))?;
    coverage(Some(&players), Some(&progression)).map(|(total, _)| (path, total))
}

fn counter(progression: Option<&Connection>) -> Option<Value> {
    progression?
        .query_row(
            "SELECT from_count,to_count,starts_at,ends_at FROM home_coverage_counter_state WHERE id=1",
            [],
            |row| {
                Ok(json!({
                    "from": number(row.get_ref(0)?)?,
                    "to": number(row.get_ref(1)?)?,
                    "startsAt": number(row.get_ref(2)?)?,
                    "endsAt": number(row.get_ref(3)?)?,
                }))
            },
        )
        .ok()
}

fn banned(bans: Option<&Connection>, progression: Option<&Connection>) -> Option<usize> {
    let mut aids = HashSet::new();
    for (db, query) in [
        (bans?, "SELECT DISTINCT aid FROM banned_accounts"),
        (
            progression?,
            "SELECT DISTINCT aid FROM upstream_ban_confirmations",
        ),
    ] {
        let mut statement = db.prepare(query).ok()?;
        let mut rows = statement.query([]).ok()?;
        while let Some(row) = rows.next().ok()? {
            let number = number(row.get_ref(0).ok()?).ok()?;
            let key = if number == 0.0 { 0 } else { number.to_bits() };
            aids.insert(key);
        }
    }
    Some(aids.len())
}

fn body(paths: &Paths) -> Value {
    let players = open(&paths.players);
    let progression = open(&paths.progression);
    let bans = open(&paths.bans);
    let totals = coverage(players.as_ref(), progression.as_ref());
    json!({
        "total": totals.map(|value| value.0),
        "syncedAt": totals.map(|value| value.1),
        "counter": counter(progression.as_ref()),
        "banned": banned(bans.as_ref(), progression.as_ref()),
    })
}

#[derive(Clone)]
struct HomeCoverage(mpsc::SyncSender<oneshot::Sender<Value>>);

impl HomeCoverage {
    fn start() -> Self {
        let paths = Paths {
            players: path(&["SQLITE_PATH"], "/data/players.db"),
            progression: path(
                &["PROGRESSION_SQLITE_PATH", "PROGRESSION_DB_PATH"],
                "/data/progression.db",
            ),
            bans: path(&["BANS_SQLITE_PATH", "BANS_DB_PATH"], "/data/bans.db"),
        };
        let (sender, receiver) = mpsc::sync_channel::<oneshot::Sender<Value>>(32);
        thread::Builder::new()
            .name("rust-home-coverage".into())
            .spawn(move || {
                while let Ok(reply) = receiver.recv() {
                    if !reply.is_closed() {
                        let _ = reply.send(body(&paths));
                    }
                }
            })
            .expect("home coverage storage thread must start");
        Self(sender)
    }

    async fn read(&self) -> Option<Value> {
        let (reply, result) = oneshot::channel();
        self.0.try_send(reply).ok()?;
        result.await.ok()
    }
}

async fn get_coverage(State(state): State<HomeCoverage>) -> Response {
    let value = state
        .read()
        .await
        .unwrap_or_else(|| json!({"total":null,"syncedAt":null,"counter":null,"banned":null}));
    (
        [("cache-control", "public, max-age=60, s-maxage=60")],
        Json(value),
    )
        .into_response()
}

pub fn router() -> Router {
    Router::new()
        .route(
            "/api/home/coverage",
            get(get_coverage)
                .options(http::options)
                .fallback(http::method_not_allowed),
        )
        .route("/api/home/coverage/", any(http::trailing))
        .with_state(HomeCoverage::start())
}
