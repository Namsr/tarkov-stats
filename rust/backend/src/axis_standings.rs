use crate::{axis_standings_sync, http};
use axum::{
    Json, Router,
    extract::State,
    http::{HeaderValue, StatusCode},
    response::{IntoResponse, Response},
    routing::{any, get},
};
use rusqlite::{Connection, OpenFlags, OptionalExtension, params};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    env,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::{Mutex as AsyncMutex, Semaphore};

mod profiles;

const PREVIEWS: &str = "WITH recorded AS (
 SELECT k.*, m.number, json_extract(m.payload,'$.time') AS played_at,
   json_extract(m.payload,'$.winner') AS winner,
   (SELECT CAST(team.key AS INTEGER) FROM json_each(m.payload,'$.teams') team,
     json_each(team.value,'$.players') player WHERE json_extract(player.value,'$.id')=k.discord_id LIMIT 1) AS team_index
 FROM axis_match_kda k JOIN axis_archive_matches m ON m.number=k.match_number
 WHERE json_extract(m.payload,'$.queueId')=?1 AND json_extract(m.payload,'$.time')>=?2
 AND (json_extract(m.payload,'$.winner')>=0 OR json_extract(m.payload,'$.winner')=-2)
 ), ranked AS (
 SELECT *, ROW_NUMBER() OVER (PARTITION BY discord_id ORDER BY played_at DESC,number DESC) AS recent_rank,
   SUM(kills) OVER (PARTITION BY discord_id) AS total_kills,
   SUM(deaths) OVER (PARTITION BY discord_id) AS total_deaths,
   SUM(assists) OVER (PARTITION BY discord_id) AS total_assists,
   COUNT(*) OVER (PARTITION BY discord_id) AS total_matches,
   AVG((kills+assists)*1.0/MAX(deaths,1)) OVER () AS league_average
 FROM recorded WHERE team_index IS NOT NULL
 ) SELECT discord_id,number,played_at,winner,team_index,kills,deaths,assists,
 total_kills,total_deaths,total_assists,total_matches,league_average
 FROM ranked WHERE recent_rank<=6 ORDER BY discord_id,played_at,number";
const KNOWN_SEASON: &str =
    "SELECT 1 FROM (SELECT payload FROM axis_archive_matches ORDER BY number DESC LIMIT 25)
 WHERE json_extract(payload,'$.queueId')=?1 AND json_extract(payload,'$.time')<?2 LIMIT 1";
const GAMES: &str = "SELECT COUNT(*) FROM axis_archive_matches WHERE json_extract(payload,'$.queueId')=?1
 AND json_extract(payload,'$.time')>=?2 AND (json_extract(payload,'$.winner')>=0 OR json_extract(payload,'$.winner')=-2)";

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Season {
    starts_at: i64,
    inferred: bool,
}
struct Preview {
    combat: Value,
    recent: Vec<Value>,
}
#[derive(Clone, Copy, PartialEq, Eq)]
struct Key {
    starts: i64,
    revision: i64,
    complete: bool,
    archive_saved: bool,
}
struct Previews {
    players: HashMap<String, Preview>,
    average: Option<f64>,
    games: Option<i64>,
}
struct View {
    body: Value,
    available: bool,
    attempted: i64,
}

struct Axis {
    path: PathBuf,
    cache: Mutex<Option<(Key, Arc<Previews>)>>,
    reader: Arc<Semaphore>,
    admission: Semaphore,
    refresh: Arc<AsyncMutex<()>>,
    args: Vec<String>,
}

impl Axis {
    fn new() -> Result<Self, Box<dyn std::error::Error>> {
        let path = env::var_os("ADMIN_ANALYTICS_SQLITE_PATH")
            .filter(|p| !p.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("/data/admin-analytics.db"));
        let args = if let Ok(url) = env::var("RUST_AXIS_STANDINGS_TEST_URL") {
            if env::var("RUST_API_BIND").as_deref() != Ok("127.0.0.1:0") {
                return Err("AXIS standings fixture requires ephemeral loopback".into());
            }
            vec!["--url".to_owned(), url]
        } else {
            Vec::new()
        };
        Ok(Self {
            path,
            cache: Mutex::default(),
            reader: Arc::new(Semaphore::new(2)),
            admission: Semaphore::new(16),
            refresh: Arc::new(AsyncMutex::new(())),
            args,
        })
    }

    fn previews(&self, db: &Connection, key: Key) -> rusqlite::Result<Arc<Previews>> {
        if let Some((_, hit)) = self
            .cache
            .lock()
            .unwrap()
            .as_ref()
            .filter(|(k, _)| *k == key)
        {
            return Ok(hit.clone());
        }
        let mut players = HashMap::<String, Preview>::new();
        let mut average = None;
        let mut statement = db.prepare(PREVIEWS)?;
        let mut rows = statement.query(params![axis_standings_sync::CHANNEL, key.starts])?;
        while let Some(row) = rows.next()? {
            average = Some(row.get::<_, f64>(12)?);
            let player = match players.entry(row.get::<_, String>(0)?) {
                std::collections::hash_map::Entry::Occupied(entry) => entry.into_mut(),
                std::collections::hash_map::Entry::Vacant(entry) => entry.insert(Preview {
                    combat: json!({"kills":row.get::<_,i64>(8)?,"deaths":row.get::<_,i64>(9)?,
                        "assists":row.get::<_,i64>(10)?,"matches":row.get::<_,i64>(11)?}),
                    recent: Vec::new(),
                }),
            };
            let winner = row.get::<_, i64>(3)?;
            let team = row.get::<_, i64>(4)?;
            let won = (winner != -2).then_some(winner == team);
            player.recent.push(json!({"number":row.get::<_,i64>(1)?,"time":row.get::<_,i64>(2)?,"won":won,
                "kills":row.get::<_,i64>(5)?,"deaths":row.get::<_,i64>(6)?,"assists":row.get::<_,i64>(7)?}));
        }
        let known = key.complete
            || db
                .query_row(
                    KNOWN_SEASON,
                    params![axis_standings_sync::CHANNEL, key.starts],
                    |_| Ok(()),
                )
                .optional()?
                .is_some();
        let games = if key.archive_saved && known {
            Some(db.query_row(
                GAMES,
                params![axis_standings_sync::CHANNEL, key.starts],
                |row| row.get(0),
            )?)
        } else {
            None
        };
        let computed = Arc::new(Previews {
            players,
            average,
            games,
        });
        *self.cache.lock().unwrap() = Some((key, computed.clone()));
        Ok(computed)
    }

    fn read(&self, now: i64) -> Result<View, Box<dyn std::error::Error>> {
        let mut db = Connection::open_with_flags(
            &self.path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        db.busy_timeout(Duration::from_millis(100))?;
        let tx = db.transaction()?;
        let view = self.read_db(&tx, now)?;
        tx.commit()?;
        Ok(view)
    }

    fn read_db(&self, tx: &Connection, now: i64) -> Result<View, Box<dyn std::error::Error>> {
        let (payload, updated, attempted, error):(Option<String>,Option<i64>,i64,i64)=tx.query_row(
            "SELECT payload,updated_at,attempted_at,last_error FROM axis_league_snapshot WHERE id=1",
            [],|row|Ok((row.get(0)?,row.get(1)?,row.get(2)?,row.get(3)?)))?;
        let saved: Option<String> = tx.query_row(
            "SELECT payload FROM axis_archive_seasons WHERE id=1",
            [],
            |row| row.get(0),
        )?;
        let season = if let Some(saved) = saved {
            serde_json::from_str::<Vec<Season>>(&saved)?
                .into_iter()
                .next()
                .ok_or("missing current AXIS season")?
        } else {
            if tx
                .query_row("SELECT 1 FROM axis_archive_matches LIMIT 1", [], |_| Ok(()))
                .optional()?
                .is_some()
            {
                return Err("AXIS archive season preparation is pending".into());
            }
            Season {
                starts_at: chrono::DateTime::parse_from_rfc3339("2026-10-16T01:59:00+03:00")?
                    .timestamp_millis(),
                inferred: false,
            }
        };
        let (complete, archive_saved): (i64, bool) = tx.query_row(
            "SELECT complete,updated_at IS NOT NULL FROM axis_archive_state WHERE id=1",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        let revision = tx.query_row(
            "SELECT revision FROM axis_preview_state WHERE id=1",
            [],
            |row| row.get::<_, i64>(0),
        )?;
        let previews = self.previews(
            tx,
            Key {
                starts: season.starts_at,
                revision,
                complete: complete != 0,
                archive_saved,
            },
        )?;
        let mut links = HashMap::new();
        {
            let mut query = tx.prepare("SELECT discord_id,aid,mode FROM axis_league_profiles")?;
            let mut rows = query.query([])?;
            while let Some(row) = rows.next()? {
                links.insert(
                    row.get::<_, String>(0)?,
                    json!({"aid":row.get::<_,i64>(1)?,"mode":row.get::<_,String>(2)?}),
                );
            }
        }
        let available = payload.is_some();
        let mut players = payload
            .as_deref()
            .map(serde_json::from_str::<Vec<Value>>)
            .transpose()?
            .unwrap_or_default();
        for player in &mut players {
            let id = player["id"].as_str().ok_or("invalid saved AXIS player")?;
            let profile = links.get(id).cloned().unwrap_or(Value::Null);
            let (combat, recent) = previews.players.get(id).map_or_else(
                || (Value::Null, json!([])),
                |preview| (preview.combat.clone(), json!(preview.recent)),
            );
            player["profile"] = profile;
            player["combatStats"] = combat;
            player["recentMatches"] = recent;
        }
        let stale = error != 0
            || updated
                .is_some_and(|at| now.saturating_sub(at) > axis_standings_sync::REFRESH_MS * 2);
        let body = json!({"averageKda":previews.average,
            "currentSeason":{"startsAt":season.starts_at,"inferred":season.inferred,"games":previews.games},
            "players":players,"updatedAt":updated,"available":available,"stale":stale});
        Ok(View {
            body,
            available,
            attempted,
        })
    }

    async fn load(self: &Arc<Self>, now: i64) -> Option<View> {
        let permit =
            tokio::time::timeout(Duration::from_secs(2), self.reader.clone().acquire_owned())
                .await
                .ok()?
                .ok()?;
        let state = self.clone();
        let read = tokio::task::spawn_blocking(move || {
            let _permit = permit;
            state.read(now).ok()
        });
        tokio::time::timeout(Duration::from_secs(3), read)
            .await
            .ok()?
            .ok()?
    }

    fn start(self: &Arc<Self>) -> Option<tokio::task::JoinHandle<()>> {
        let guard = self.refresh.clone().try_lock_owned().ok()?;
        let args = self.args.clone();
        Some(tokio::spawn(async move {
            let _lock = guard;
            let _ = tokio::task::spawn_blocking(move || {
                axis_standings_sync::run(&args).map(drop).map_err(|_| ())
            })
            .await;
        }))
    }
}

fn result(status: StatusCode, body: Value) -> Response {
    let mut res = (status, Json(body)).into_response();
    res.headers_mut()
        .insert("cache-control", HeaderValue::from_static("no-store"));
    res
}
async fn route(State(state): State<Arc<Axis>>) -> Response {
    let unavailable = || {
        result(
            StatusCode::SERVICE_UNAVAILABLE,
            json!({"error":"axis_league_unavailable"}),
        )
    };
    let Ok(_admission) = state.admission.try_acquire() else {
        return unavailable();
    };
    let now = crate::now_ms();
    let Some(initial) = state.load(now).await else {
        return unavailable();
    };
    if initial.available {
        if now.saturating_sub(initial.attempted) >= axis_standings_sync::REFRESH_MS {
            drop(state.start());
        }
        return result(StatusCode::OK, initial.body);
    }
    // Cold requests may wait briefly for the native publisher, but it can
    // finish a bounded retry in the background if the HTTP caller leaves.
    let first = async {
        if let Some(refresh) = state.start() {
            let _ = refresh.await;
        } else {
            let _lock = state.refresh.lock().await;
        }
    };
    let _ = tokio::time::timeout(Duration::from_secs(14), first).await;
    let final_view = state.load(crate::now_ms()).await.unwrap_or(initial);
    result(
        if final_view.available {
            StatusCode::OK
        } else {
            StatusCode::SERVICE_UNAVAILABLE
        },
        final_view.body,
    )
}
pub(crate) fn router(production: bool) -> Result<Router, Box<dyn std::error::Error>> {
    let state = Arc::new(Axis::new()?);
    Ok(Router::new()
        .route(
            "/api/axis-league",
            get(route)
                .options(http::options)
                .fallback(http::method_not_allowed),
        )
        .route("/api/axis-league/", any(http::trailing))
        .with_state(state.clone())
        .merge(profiles::router(state, production)))
}
