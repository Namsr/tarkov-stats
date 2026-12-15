use crate::{config, http};
use axum::{
    Json, Router,
    extract::{RawQuery, State},
    http::{HeaderValue, StatusCode},
    response::{IntoResponse, Response},
    routing::{any, get},
};
use rusqlite::{
    Connection, OpenFlags, OptionalExtension, params, params_from_iter, types::Value as Sql,
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::VecDeque,
    env,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::Semaphore;

mod decorate;
pub(crate) use decorate::decorate as decorate_matches;
const PAGE_SIZE: i64 = 25;
const MAX_MATCH_BYTES: i64 = 1_048_576;
const MAX_PAGE_BYTES: usize = 8 * 1024 * 1024;
const CHANNEL: &str = "1343726040421367842";

enum Selection {
    Match(i64),
    Page {
        page: i64,
        season: String,
        map: Option<String>,
    },
}
pub(crate) fn positive(raw: &str, max_len: usize, limit: i64) -> Option<i64> {
    if raw.is_empty()
        || raw.len() > max_len
        || raw.starts_with('0')
        || !raw.bytes().all(|c| c.is_ascii_digit())
    {
        return None;
    }
    raw.parse::<i64>().ok().filter(|n| (1..=limit).contains(n))
}
fn select(query: Option<&str>) -> Result<Selection, &'static str> {
    let all = url::form_urlencoded::parse(query.unwrap_or("").as_bytes());
    let pick = |key: &str| {
        all.clone()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.into_owned())
    };
    let page = pick("page").unwrap_or_else(|| "1".into());
    let season = pick("season");
    let id = pick("match");
    let map = pick("map");
    if map.as_deref().is_some_and(|s| {
        config::trim(s).is_empty()
            || s.encode_utf16().count() > 200
            || s.chars().any(|c| c <= '\u{001f}' || c == '\u{007f}')
            || id.is_some()
    }) {
        return Err("invalid_map");
    }
    if let Some(id) = id {
        let n = positive(&id, 9, 999_999_999).ok_or("invalid_match")?;
        if page != "1" || season.as_deref().is_some_and(|s| s != "all") {
            return Err("invalid_match");
        }
        return Ok(Selection::Match(n));
    }
    let page = positive(&page, 6, 100_000).ok_or("invalid_page")?;
    let season = season.unwrap_or_else(|| "all".into());
    if !matches!(season.as_str(), "all" | "current")
        && !season
            .strip_prefix("match-")
            .is_some_and(|s| positive(s, 9, 999_999_999).is_some())
    {
        return Err("invalid_page");
    }
    Ok(Selection::Page { page, season, map })
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Season {
    id: String,
    starts_at: i64,
    ends_at: Option<i64>,
    current: bool,
}
struct Archive {
    complete: bool,
    updated: Option<i64>,
    error: bool,
}
impl Archive {
    fn get(db: &Connection) -> rusqlite::Result<Self> {
        db.query_row(
            "SELECT complete,updated_at,last_error FROM axis_archive_state WHERE id=1",
            [],
            |r| {
                Ok(Self {
                    complete: r.get(0)?,
                    updated: r.get(1)?,
                    error: r.get(2)?,
                })
            },
        )
    }
    fn stale(&self, now: i64) -> bool {
        self.error
            || self
                .updated
                .is_some_and(|at| now.saturating_sub(at) > 600_000)
    }
}
#[derive(PartialEq, Eq)]
struct Key {
    file: (u64, u64),
    updated: Option<i64>,
    version: (i64, i64, i64),
    bounds: Option<(i64, Option<i64>)>,
}
type SummaryCache = Mutex<VecDeque<(Key, Value)>>;
struct History {
    path: PathBuf,
    cache: SummaryCache,
    pending: Arc<Semaphore>,
}
pub(crate) fn identity(meta: &std::fs::Metadata) -> (u64, u64) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        (meta.dev(), meta.ino())
    }
    #[cfg(not(unix))]
    {
        (
            meta.len(),
            meta.created()
                .ok()
                .and_then(|d| d.duration_since(std::time::SystemTime::UNIX_EPOCH).ok())
                .map_or(0, |d| d.as_nanos() as u64),
        )
    }
}
fn error() -> rusqlite::Error {
    rusqlite::Error::InvalidQuery
}
fn parse(raw: String) -> rusqlite::Result<Value> {
    serde_json::from_str(&raw).map_err(|_| error())
}

fn summary(
    db: &Connection,
    archive: &Archive,
    cache: &SummaryCache,
    file: (u64, u64),
    season: Option<&Season>,
    clause: &str,
    args: &[Sql],
) -> rusqlite::Result<Value> {
    let version: (i64, i64, i64) = db.query_row(
        "SELECT s.revision,p.version,p.revision FROM axis_preview_state s
        JOIN axis_prediction_state p ON p.id=s.id WHERE s.id=1",
        [],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )?;
    let key = Key {
        file,
        updated: archive.updated,
        version,
        bounds: season.map(|s| (s.starts_at, s.ends_at)),
    };
    if let Ok(cache) = cache.lock()
        && let Some((_, value)) = cache.iter().find(|(seen, _)| seen == &key)
    {
        return Ok(value.clone());
    }
    let decisive = "(json_extract(payload,'$.winner')>=0 OR json_extract(payload,'$.winner')=-2)";
    let conjunction = if clause.is_empty() {
        " WHERE "
    } else {
        " AND "
    };
    let completed =
        format!("SELECT number,payload FROM axis_archive_matches{clause}{conjunction}{decisive}");
    let valid =
        version.1 == i64::from(axis_probability::AXIS_PREDICTION_VERSION) && version.2 == version.0;
    let sql=format!("SELECT COUNT(*),COALESCE(SUM(json_extract(payload,'$.winner')=0),0),
        COALESCE(SUM(json_extract(payload,'$.winner')=1),0),COUNT(CASE WHEN json_extract(payload,'$.winner') IN(0,1)
        THEN p.number END),AVG(CASE WHEN json_extract(payload,'$.winner') IN(0,1) THEN p.a END)
        FROM ({completed}) m LEFT JOIN axis_match_predictions p ON p.number=m.number AND ?");
    let stat:Value = db.query_row(&sql,params_from_iter(args.iter().cloned().chain([Sql::Integer(i64::from(valid))])),|r|{
        let count:i64=r.get(3)?;
        let a:Option<f64>=r.get(4)?;
        Ok(json!({"played":r.get::<_,i64>(0)?,"winsA":r.get::<_,i64>(1)?,"winsB":r.get::<_,i64>(2)?,
            "averageWinProbability":a.filter(|_|count!=0).map(|a|json!({"matches":count,"a":a,"b":1.0-a}))}))
    })?;
    let task=format!("SELECT name,COUNT(*) FROM (SELECT DISTINCT m.number,map.value AS name FROM ({completed}) m,
        json_each(m.payload,'$.maps') map WHERE map.type='text') GROUP BY name ORDER BY count(*) DESC,name COLLATE NOCASE,name");
    let mut stmt = db.prepare(&task)?;
    let mut stat = stat;
    stat["maps"] = json!(
        stmt.query_map(params_from_iter(args), |r| Ok(
            json!({"name":r.get::<_,String>(0)?,"matches":r.get::<_,i64>(1)?})
        ))?
        .collect::<rusqlite::Result<Vec<_>>>()?
    );
    if let Ok(mut cache) = cache.lock() {
        if cache.len() >= 16 {
            cache.pop_front();
        }
        cache.push_back((key, stat.clone()));
    }
    Ok(stat)
}
fn page(
    db: &Connection,
    state: &History,
    archive: &Archive,
    file: (u64, u64),
    selection: Selection,
    now: i64,
) -> rusqlite::Result<(Value, StatusCode)> {
    let available = archive.updated.is_some();
    let mut body = json!({"updatedAt":archive.updated,"available":available,"stale":archive.stale(now),
        "archiveComplete":archive.complete});
    let status = match selection {
        Selection::Match(number) => {
            let raw = db
                .query_row(
                    "SELECT CASE WHEN length(CAST(payload AS BLOB))<=?2 THEN payload END
                FROM axis_archive_matches WHERE number=?1",
                    params![number, MAX_MATCH_BYTES],
                    |r| r.get::<_, String>(0),
                )
                .optional()?;
            let values = raw.map(parse).transpose()?.into_iter().collect::<Vec<_>>();
            body["page"] = json!(1);
            body["pages"] = json!(1);
            body["total"] = json!(values.len());
            body["season"] = json!("all");
            body["matchNumber"] = json!(number);
            let found = !values.is_empty();
            body["matches"] = json!(decorate::decorate(db, values)?);
            if !available {
                StatusCode::SERVICE_UNAVAILABLE
            } else if !found {
                StatusCode::NOT_FOUND
            } else {
                StatusCode::OK
            }
        }
        Selection::Page { page, season, map } => {
            let saved = db.query_row(
                "SELECT CASE WHEN length(CAST(payload AS BLOB))<=262144 THEN payload END
                FROM axis_archive_seasons WHERE id=1",
                [],
                |r| r.get::<_, String>(0),
            )?;
            let saved = parse(saved)?;
            let info: Vec<Season> = serde_json::from_value(saved.clone()).map_err(|_| error())?;
            let chosen = info.iter().find(|entry| entry.id == season);
            if season != "all" && chosen.is_none() {
                return Ok((json!({"error":"invalid_season"}), StatusCode::BAD_REQUEST));
            }
            let mut range = String::new();
            let mut bounds = Vec::new();
            if let Some(chosen) = chosen {
                range.push_str(" WHERE json_extract(payload,'$.queueId')=? AND json_extract(payload,'$.time')>=?");
                bounds.extend([Sql::Text(CHANNEL.into()), Sql::Integer(chosen.starts_at)]);
                if let Some(end) = chosen.ends_at {
                    range.push_str(" AND json_extract(payload,'$.time')<?");
                    bounds.push(Sql::Integer(end));
                }
            }
            body["summary"] = summary(db, archive, &state.cache, file, chosen, &range, &bounds)?;
            if let Some(map) = map {
                range.push_str(if range.is_empty() { " WHERE " } else { " AND " });
                range.push_str("EXISTS (SELECT 1 FROM json_each(axis_archive_matches.payload,'$.maps') WHERE value=?)");
                bounds.push(Sql::Text(map.clone()));
                body["map"] = json!(map);
            }
            let total: i64 = db.query_row(
                &format!("SELECT COUNT(*) FROM axis_archive_matches{range}"),
                params_from_iter(&bounds),
                |r| r.get(0),
            )?;
            let mut stmt = db.prepare(&format!(
                "SELECT CASE WHEN length(CAST(payload AS BLOB))<={MAX_MATCH_BYTES} THEN payload END
                    FROM axis_archive_matches{range} ORDER BY number DESC LIMIT ? OFFSET ?"
            ))?;
            bounds.extend([
                Sql::Integer(PAGE_SIZE),
                Sql::Integer((page - 1) * PAGE_SIZE),
            ]);
            let mut values = Vec::new();
            let mut size = 0_usize;
            for raw in stmt.query_map(params_from_iter(bounds), |r| r.get::<_, String>(0))? {
                let raw = raw?;
                size = size.saturating_add(raw.len());
                if size > MAX_PAGE_BYTES {
                    return Err(error());
                }
                values.push(parse(raw)?);
            }
            body["page"] = json!(page);
            body["total"] = json!(total);
            body["pages"] = json!(((total + PAGE_SIZE - 1) / PAGE_SIZE).max(1));
            body["season"] = json!(season);
            body["seasons"] = if archive.complete {
                saved
            } else {
                json!(
                    saved
                        .as_array()
                        .ok_or_else(error)?
                        .iter()
                        .zip(info.iter())
                        .filter(|(_, s)| s.current)
                        .map(|(value, _)| value)
                        .collect::<Vec<_>>()
                )
            };
            body["matches"] = json!(decorate::decorate(db, values)?);
            if available {
                StatusCode::OK
            } else {
                StatusCode::SERVICE_UNAVAILABLE
            }
        }
    };
    Ok((body, status))
}
fn read(state: &History, selection: Selection, now: i64) -> rusqlite::Result<(Value, StatusCode)> {
    let file = std::fs::metadata(&state.path).map_err(|_| error())?;
    let mut db = Connection::open_with_flags(&state.path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let opened = std::fs::metadata(&state.path).map_err(|_| error())?;
    if identity(&file) != identity(&opened) {
        return Err(error());
    }
    db.busy_timeout(Duration::from_millis(250))?;
    let tx = db.transaction()?;
    let archive = Archive::get(&tx)?;
    page(&tx, state, &archive, identity(&file), selection, now)
}
fn result(status: StatusCode, body: Value) -> Response {
    let mut response = (status, Json(body)).into_response();
    response
        .headers_mut()
        .insert("cache-control", HeaderValue::from_static("no-store"));
    response
}
async fn handler(State(state): State<Arc<History>>, RawQuery(q): RawQuery) -> Response {
    let search = match select(q.as_deref()) {
        Ok(search) => search,
        Err(issue) => return result(StatusCode::BAD_REQUEST, json!({"error":issue})),
    };
    let unavailable = || {
        result(
            StatusCode::SERVICE_UNAVAILABLE,
            json!({"error":"axis_history_unavailable"}),
        )
    };
    let Ok(permit) = state.pending.clone().try_acquire_owned() else {
        return unavailable();
    };
    let request = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        read(&state, search, crate::now_ms())
    });
    match tokio::time::timeout(Duration::from_secs(2), request)
        .await
        .ok()
        .and_then(Result::ok)
        .and_then(Result::ok)
    {
        Some((body, status)) => result(status, body),
        None => unavailable(),
    }
}
pub(crate) fn router() -> Router {
    let path = env::var_os("ADMIN_ANALYTICS_SQLITE_PATH")
        .filter(|p| !p.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/data/admin-analytics.db"));
    Router::new()
        .route(
            "/api/axis-league/history",
            get(handler)
                .options(http::options)
                .fallback(http::method_not_allowed),
        )
        .route("/api/axis-league/history/", any(http::trailing))
        .with_state(Arc::new(History {
            path,
            cache: Mutex::default(),
            pending: Arc::new(Semaphore::new(4)),
        }))
}
