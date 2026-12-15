use crate::{
    axis_history::{decorate_matches, identity, positive},
    axis_player_summary::{self, Input},
    axis_standings_sync::{CHANNEL, REFRESH_MS},
    config, http,
};
use axum::{
    Json, Router,
    extract::{RawQuery, State},
    http::{HeaderValue, StatusCode},
    response::{IntoResponse, Response},
    routing::{any, get},
};
use rusqlite::{Connection, OpenFlags, OptionalExtension, params_from_iter, types::Value as Sql};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::{HashMap, VecDeque},
    env,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::Semaphore;

mod baseline;
const LIMIT: i64 = 10;
const MAX_PAYLOAD_BYTES: usize = 48 * 1024 * 1024;
type Reply = (StatusCode, Value);
type Read = Result<Reply, Box<dyn std::error::Error>>;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Filter {
    All,
    Win,
    Loss,
}
struct Query {
    aid: i64,
    season: String,
    page: i64,
    filter: Filter,
}
impl Query {
    fn parse(raw: Option<&str>) -> Option<Self> {
        let decoded = url::form_urlencoded::parse(raw.unwrap_or("").as_bytes());
        let get = |key: &str| {
            decoded
                .clone()
                .find(|(k, _)| k == key)
                .map(|(_, v)| v.into_owned())
        };
        let aid = config::player_id(&get("aid")?)?;
        let page = positive(&get("page").unwrap_or_else(|| "1".into()), 6, 100_000)?;
        let season = get("season").unwrap_or_else(|| "current".into());
        if !matches!(season.as_str(), "all" | "current")
            && !season
                .strip_prefix("match-")
                .is_some_and(|s| positive(s, 9, 999_999_999).is_some())
        {
            return None;
        }
        let filter = match get("result").as_deref() {
            None | Some("all") => Filter::All,
            Some("win") => Filter::Win,
            Some("loss") => Filter::Loss,
            _ => return None,
        };
        Some(Self {
            aid,
            season,
            page,
            filter,
        })
    }
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Season {
    id: String,
    starts_at: i64,
    ends_at: Option<i64>,
    current: bool,
}
#[derive(Clone, PartialEq, Eq)]
struct Scope {
    file: (u64, u64),
    revision: i64,
    season: String,
    bounds: Option<(i64, Option<i64>)>,
}
#[derive(PartialEq, Eq)]
struct Key {
    scope: Scope,
    aid: i64,
    id: String,
    complete: bool,
}
type Baseline = (Value, Option<f64>, Option<f64>);
struct PlayerRoute {
    path: PathBuf,
    pending: Arc<Semaphore>,
    summaries: Mutex<VecDeque<(Key, Value)>>,
    baselines: Mutex<VecDeque<(Scope, Baseline)>>,
}
fn store<K, V>(storage: &Mutex<VecDeque<(K, V)>>, key: K, value: V, cap: usize) {
    if let Ok(mut cache) = storage.lock() {
        if cache.len() >= cap {
            cache.pop_front();
        }
        cache.push_back((key, value));
    }
}
fn cached<K: PartialEq, V: Clone>(storage: &Mutex<VecDeque<(K, V)>>, key: &K) -> Option<V> {
    storage
        .lock()
        .ok()?
        .iter()
        .find(|(k, _)| k == key)
        .map(|(_, v)| v.clone())
}
fn error(status: StatusCode, id: &str) -> Reply {
    (status, json!({"error":id}))
}
fn value(raw: Option<String>) -> Result<Value, Box<dyn std::error::Error>> {
    match raw {
        None => Ok(Value::Null),
        Some(text) if text.len() <= MAX_PAYLOAD_BYTES => Ok(serde_json::from_str(&text)?),
        _ => Err("AXIS payload exceeds size limit".into()),
    }
}
type Players = (Vec<Value>, Option<i64>, bool);
fn players(db: &Connection) -> Result<Players, Box<dyn std::error::Error>> {
    let (payload, at, error): (Option<String>, Option<i64>, bool) = db.query_row(
        "SELECT payload,updated_at,last_error FROM axis_league_snapshot WHERE id=1",
        [],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )?;
    let result = if payload.is_some() {
        serde_json::from_value(value(payload)?)?
    } else {
        Vec::new()
    };
    Ok((result, at, error))
}
fn lookup(
    db: &Connection,
    aid: i64,
    latest: &[Value],
) -> Result<Option<(String, Value)>, Box<dyn std::error::Error>> {
    let mut stmt = db.prepare(
        "SELECT discord_id,mode FROM axis_league_profiles WHERE aid=?1
        ORDER BY mode='arena' DESC,discord_id LIMIT 2",
    )?;
    let candidates = stmt
        .query_map([aid], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let Some((id, _)) = candidates
        .first()
        .filter(|(_, mode)| mode == "arena" || candidates.len() == 1)
    else {
        return Ok(None);
    };
    let historical;
    let item = if let Some(row) = latest.iter().find(|p| p["id"] == id.as_str()) {
        Some(row)
    } else {
        historical = value(
            db.query_row(
                "SELECT m.payload FROM axis_match_participants p
                JOIN axis_archive_matches m ON m.number=p.match_number WHERE p.discord_id=?1
                AND json_extract(m.payload,'$.queueId')=?2 ORDER BY p.match_number DESC LIMIT 1",
                [id.as_str(), CHANNEL],
                |r| r.get::<_, String>(0),
            )
            .optional()?,
        )?;
        members(&historical).find(|entry| entry["id"] == id.as_str())
    };
    let name = item.and_then(|p| p["name"].as_str()).unwrap_or(id);
    let avatar = item.and_then(|p| p["avatarUrl"].as_str());
    Ok(Some((
        id.clone(),
        json!({"id":id,"name":name,"avatarUrl":avatar,"profile":{"aid":aid,"mode":"arena"}}),
    )))
}
fn members(value: &Value) -> impl Iterator<Item = &Value> {
    value["teams"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|team| team["players"].as_array().into_iter().flatten())
}
fn history_rows(
    db: &Connection,
    sql: &str,
    args: &[Sql],
) -> Result<Vec<Value>, Box<dyn std::error::Error>> {
    let mut stmt = db.prepare(sql)?;
    let mut result = Vec::new();
    let mut bytes = 0_usize;
    for raw in stmt.query_map(params_from_iter(args), |r| r.get::<_, String>(0))? {
        let raw = raw?;
        bytes = bytes.saturating_add(raw.len());
        if bytes > MAX_PAYLOAD_BYTES {
            return Err("AXIS history exceeds summary budget".into());
        }
        result.push(serde_json::from_str(&raw)?);
    }
    Ok(result)
}
fn decorate_summary(db: &Connection, id: &str, matches: &mut [Value]) -> rusqlite::Result<()> {
    let links: HashMap<String, Value> = db
        .prepare("SELECT discord_id,aid,mode FROM axis_league_profiles")?
        .query_map([], |r| {
            Ok((
                r.get(0)?,
                json!({"aid":r.get::<_,i64>(1)?,"mode":r.get::<_,String>(2)?}),
            ))
        })?
        .collect::<rusqlite::Result<_>>()?;
    let kdas:HashMap<i64,Value>=db.prepare("SELECT match_number,kills,deaths,assists FROM axis_match_kda WHERE discord_id=?1")?
        .query_map([id],|r|Ok((r.get(0)?,json!({"kills":r.get::<_,i64>(1)?,"deaths":r.get::<_,i64>(2)?,"assists":r.get::<_,i64>(3)?}))))?
        .collect::<rusqlite::Result<_>>()?;
    for m in matches {
        let n = m["number"].as_i64().ok_or(rusqlite::Error::InvalidQuery)?;
        for team in m["teams"]
            .as_array_mut()
            .ok_or(rusqlite::Error::InvalidQuery)?
        {
            for member in team["players"]
                .as_array_mut()
                .ok_or(rusqlite::Error::InvalidQuery)?
            {
                let key = member["id"].as_str().ok_or(rusqlite::Error::InvalidQuery)?;
                let kda = if key == id {
                    kdas.get(&n).cloned().unwrap_or(Value::Null)
                } else {
                    Value::Null
                };
                let link = links.get(key).cloned().unwrap_or(Value::Null);
                member["profile"] = link;
                member["kda"] = kda;
            }
        }
    }
    Ok(())
}
const JOIN: &str = " FROM axis_match_participants p JOIN axis_archive_matches m ON m.number=p.match_number WHERE p.discord_id=? AND ";

fn query(state: &PlayerRoute, request: Query, now: i64) -> Read {
    let stamp = identity(&std::fs::metadata(&state.path)?);
    let mut db = Connection::open_with_flags(&state.path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    if stamp != identity(&std::fs::metadata(&state.path)?) {
        return Err("AXIS database changed during open".into());
    }
    db.busy_timeout(Duration::from_millis(250))?;
    let tx = db.transaction()?;
    let (standing, saved_at, saved_error) = players(&tx)?;
    let Some((id, person)) = lookup(&tx, request.aid, &standing)? else {
        return Ok(error(StatusCode::NOT_FOUND, "axis_player_not_linked"));
    };
    let prepared: bool = tx.query_row(
        "SELECT ready FROM axis_participant_migration WHERE id=1",
        [],
        |r| r.get(0),
    )?;
    if !prepared {
        return Err("AXIS player index is not ready".into());
    }
    let saved = value(tx.query_row(
        "SELECT payload FROM axis_archive_seasons WHERE id=1",
        [],
        |r| r.get(0),
    )?)?;
    let seasons: Vec<Season> = serde_json::from_value(saved.clone())?;
    let selected = seasons.iter().find(|s| s.id == request.season);
    if request.season != "all" && selected.is_none() {
        return Ok(error(StatusCode::BAD_REQUEST, "invalid_season"));
    }
    let (complete, archive_at, archive_error): (bool, Option<i64>, bool) = tx.query_row(
        "SELECT complete,updated_at,last_error FROM axis_archive_state WHERE id=1",
        [],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )?;
    let revision: i64 = tx.query_row(
        "SELECT revision FROM axis_player_state WHERE id=1",
        [],
        |r| r.get(0),
    )?;
    let is_current = selected.is_some_and(|s| s.current);
    let dates = selected.map(|s| (s.starts_at, s.ends_at));
    let scope = Scope {
        file: stamp,
        revision,
        season: request.season.clone(),
        bounds: dates,
    };
    let key = Key {
        scope: scope.clone(),
        aid: request.aid,
        id: id.clone(),
        complete,
    };
    let mut conditions = "json_extract(m.payload,'$.queueId')=?".to_owned();
    let mut bounds = vec![Sql::Text(CHANNEL.into())];
    if let Some((since, end)) = dates {
        conditions.push_str(" AND json_extract(m.payload,'$.time')>=?");
        bounds.push(Sql::Integer(since));
        if let Some(end) = end {
            conditions.push_str(" AND json_extract(m.payload,'$.time')<?");
            bounds.push(Sql::Integer(end));
        }
    }
    let mut history_args = vec![Sql::Text(id.clone())];
    history_args.extend(bounds.iter().cloned());
    let mut data = if let Some(value) = cached(&state.summaries, &key) {
        value
    } else {
        let (averages, kda, recent) = if let Some(b) = cached(&state.baselines, &scope) {
            b
        } else {
            let b = baseline::baseline(&tx, &standing, is_current, &conditions, &bounds)?;
            store(&state.baselines, scope, b.clone(), 16);
            b
        };
        let mut matches = history_rows(
            &tx,
            &format!("SELECT m.payload{JOIN}{conditions} ORDER BY m.number DESC"),
            &history_args,
        )?;
        decorate_summary(&tx, &id, &mut matches)?;
        let model: Input = serde_json::from_value(
            json!({"identity":person,"matches":matches,"players":standing,
            "current":is_current,"averages":averages,"averageKda":kda,"archiveComplete":complete}),
        )?;
        let mut built = axis_player_summary::build(&model)?;
        built["averageRecentKda"] = json!(recent);
        store(&state.summaries, key, built.clone(), 32);
        built
    };
    let total_where = match request.filter {
        Filter::All => "",
        Filter::Win => " AND json_extract(m.payload,'$.winner')=p.team_index",
        Filter::Loss => {
            " AND json_extract(m.payload,'$.winner')>=0 AND json_extract(m.payload,'$.winner')<>p.team_index"
        }
    };
    let statement = format!("{JOIN}{conditions}{total_where}");
    let total: i64 = tx.query_row(
        &format!("SELECT COUNT(*){statement}"),
        params_from_iter(&history_args),
        |r| r.get(0),
    )?;
    history_args.extend([
        Sql::Integer(LIMIT),
        Sql::Integer((request.page - 1) * LIMIT),
    ]);
    let page = history_rows(
        &tx,
        &format!("SELECT m.payload{statement} ORDER BY m.number DESC LIMIT ? OFFSET ?"),
        &history_args,
    )?;
    let decorated = decorate_matches(&tx, page)?;
    let show_seasons = if complete {
        saved
    } else {
        json!(
            saved
                .as_array()
                .into_iter()
                .flatten()
                .zip(&seasons)
                .filter(|(_, s)| s.current)
                .map(|(value, _)| value)
                .collect::<Vec<_>>()
        )
    };
    let updated = archive_at.or(saved_at);
    let stale = archive_error
        || saved_error
        || updated.is_some_and(|at| now.saturating_sub(at) > REFRESH_MS * 2);
    data["aid"] = json!(request.aid);
    data["season"] = json!(request.season);
    data["updatedAt"] = json!(updated);
    data["stale"] = json!(stale);
    data["history"] = json!({"page":request.page,"pages":((total+LIMIT-1)/LIMIT).max(1),"total":total,
        "matches":decorated,"season":request.season,"seasons":show_seasons,"archiveComplete":complete,
        "updatedAt":archive_at,"available":archive_at.is_some(),"stale":stale});
    Ok((StatusCode::OK, data))
}
fn send((status, body): Reply) -> Response {
    let mut response = (status, Json(body)).into_response();
    response
        .headers_mut()
        .insert("cache-control", HeaderValue::from_static("no-store"));
    response
}
async fn route(State(state): State<Arc<PlayerRoute>>, RawQuery(raw): RawQuery) -> Response {
    let Some(request) = Query::parse(raw.as_deref()) else {
        return send(error(StatusCode::BAD_REQUEST, "invalid_axis_player"));
    };
    let failed = || {
        send(error(
            StatusCode::SERVICE_UNAVAILABLE,
            "axis_player_unavailable",
        ))
    };
    let Ok(permit) = state.pending.clone().try_acquire_owned() else {
        return failed();
    };
    let result = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        query(&state, request, crate::now_ms()).ok()
    });
    match tokio::time::timeout(Duration::from_secs(3), result)
        .await
        .ok()
        .and_then(Result::ok)
        .flatten()
    {
        Some(reply) => send(reply),
        None => failed(),
    }
}
pub(crate) fn router() -> Router {
    let path = env::var_os("ADMIN_ANALYTICS_SQLITE_PATH")
        .filter(|p| !p.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/data/admin-analytics.db"));
    Router::new()
        .route(
            "/api/axis-league/player",
            get(route)
                .options(http::options)
                .fallback(http::method_not_allowed),
        )
        .route("/api/axis-league/player/", any(http::trailing))
        .with_state(Arc::new(PlayerRoute {
            path,
            pending: Arc::new(Semaphore::new(4)),
            summaries: Mutex::default(),
            baselines: Mutex::default(),
        }))
}
