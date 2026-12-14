use crate::{
    auth_callback::signing_key, auth_me::session_subject, axis_access::can_moderate,
    axis_history::positive, config, http, showcase_admin::private,
};
use axum::{
    Router,
    extract::{RawQuery, State},
    http::{HeaderMap, StatusCode},
    response::Response,
    routing::{any, get},
};
use ring::hmac;
use rusqlite::{Connection, OpenFlags, OptionalExtension, params_from_iter};
use serde::Serialize;
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    env,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use tokio::sync::Semaphore;

mod review;
#[cfg(all(feature = "axis-ocr-onnx", feature = "axis-ocr-vips"))]
pub(crate) use review::uploaded_review;

const MAX_MATCH: i64 = 1024 * 1024;
struct ContextState {
    archive: PathBuf,
    players: PathBuf,
    key: Option<hmac::Key>,
    admin: Option<String>,
    pending: Arc<Semaphore>,
}
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Participant {
    discord_id: String,
    team_index: usize,
    history_name: String,
    arena_nickname: Option<String>,
}
type Roster = Vec<Participant>;
fn roster(payload: &Value, n: i64) -> Option<Roster> {
    if payload["number"].as_i64() != Some(n) {
        return None;
    }
    let teams = payload["teams"].as_array()?;
    if teams.len() != 2 {
        return None;
    }
    let mut ids = HashSet::with_capacity(10);
    let mut present = Vec::with_capacity(10);
    for (team_index, team) in teams.iter().enumerate() {
        let players = team["players"].as_array()?;
        if players.len() != 5 {
            return None;
        }
        for player in players {
            let id = player["id"].as_str().filter(|v| !v.is_empty())?;
            if !ids.insert(id) {
                return None;
            }
            present.push(Participant {
                discord_id: id.into(),
                team_index,
                history_name: player["name"].as_str()?.into(),
                arena_nickname: None,
            });
        }
    }
    Some(present)
}
fn names(
    db: &Connection,
    aids: &HashMap<String, i64>,
    participants: &mut [Participant],
) -> rusqlite::Result<()> {
    let ids = aids.values().copied().collect::<HashSet<_>>();
    if ids.is_empty() {
        return Ok(());
    }
    let placeholders = vec!["?"; ids.len()].join(",");
    let sql=format!("SELECT s.aid,p.nickname FROM arena_mode_stats s
        JOIN mode_players p ON p.mode='arena' AND p.aid=s.aid
        WHERE s.aid IN ({placeholders}) AND s.arena_mode IN ('overall','teamFight','lastHero','checkpoint','blastGang','shootOutDuo')
          AND NOT EXISTS (SELECT 1 FROM excluded_players e WHERE e.aid=s.aid)
        GROUP BY s.aid,p.nickname HAVING COUNT(DISTINCT s.arena_mode)=6");
    let found = db
        .prepare(&sql)?
        .query_map(params_from_iter(ids), |r| {
            Ok((r.get(0)?, r.get::<_, Option<String>>(1)?))
        })?
        .collect::<rusqlite::Result<HashMap<i64, Option<String>>>>()?;
    for p in participants {
        p.arena_nickname = aids
            .get(&p.discord_id)
            .and_then(|id| found.get(id))
            .and_then(Option::as_deref)
            .map(config::trim)
            .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("unknown"))
            .map(str::to_owned);
    }
    Ok(())
}
fn open(path: &Path) -> rusqlite::Result<Connection> {
    let db = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    db.busy_timeout(Duration::from_millis(250))?;
    Ok(db)
}
type ResultBody = (StatusCode, Value);
fn error(status: StatusCode, id: &str) -> ResultBody {
    (status, json!({"error":id}))
}
fn unavailable() -> ResultBody {
    error(StatusCode::SERVICE_UNAVAILABLE, "ocr_context_unavailable")
}
fn prepare(
    state: &ContextState,
    sub: &str,
    admin: bool,
    number: Option<i64>,
) -> Result<ResultBody, Box<dyn std::error::Error>> {
    if admin && number.is_none() {
        return Ok(error(StatusCode::BAD_REQUEST, "invalid_match"));
    }
    let mut db = match open(&state.archive) {
        Ok(db) => db,
        Err(_) if !admin => return Ok(error(StatusCode::FORBIDDEN, "Forbidden")),
        Err(e) => return Err(e.into()),
    };
    let tx = db.transaction()?;
    if !admin && !can_moderate(&tx, sub) {
        return Ok(error(StatusCode::FORBIDDEN, "Forbidden"));
    }
    let Some(number) = number else {
        return Ok(error(StatusCode::BAD_REQUEST, "invalid_match"));
    };
    let raw:Option<String>=tx.query_row(
        "SELECT CASE WHEN length(CAST(payload AS BLOB))<=?2 THEN payload END FROM axis_archive_matches WHERE number=?1",
        [number,MAX_MATCH],|r|r.get(0),
    ).optional()?;
    let Some(raw) = raw else {
        return Ok(error(StatusCode::NOT_FOUND, "match_not_found"));
    };
    let payload: Value = serde_json::from_str(&raw)?;
    if payload["number"].as_i64() != Some(number) {
        return Ok(error(StatusCode::NOT_FOUND, "match_not_found"));
    }
    let Some(mut roster) = roster(&payload, number) else {
        return Ok(error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "unsupported_roster",
        ));
    };
    let aids = linked_aids(&tx, &roster)?;
    tx.commit()?;
    // The old profile projection treats a missing/unavailable Arena snapshot as no alias per player.
    if !aids.is_empty()
        && let Ok(db) = open(&state.players)
    {
        let _ = names(&db, &aids, &mut roster);
    }
    Ok((
        StatusCode::OK,
        json!({"matchNumber":number,"participants":roster}),
    ))
}
fn linked_aids(db: &Connection, roster: &[Participant]) -> rusqlite::Result<HashMap<String, i64>> {
    let mut stmt = db.prepare(
        "SELECT discord_id,aid FROM axis_league_profiles WHERE discord_id IN (?,?,?,?,?,?,?,?,?,?)",
    )?;
    stmt.query_map(
        params_from_iter(roster.iter().map(|p| &p.discord_id)),
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?
    .collect()
}
#[cfg(all(feature = "axis-ocr-onnx", feature = "axis-ocr-vips"))]
pub(crate) enum UploadRoster {
    Missing,
    Unsupported,
    Found(Value),
}
#[cfg(all(feature = "axis-ocr-onnx", feature = "axis-ocr-vips"))]
pub(crate) fn for_upload(
    path: &Path,
    players: &Path,
    number: i64,
) -> Result<UploadRoster, Box<dyn std::error::Error>> {
    let mut db = open(path)?;
    let tx = db.transaction()?;
    let raw:Option<String>=tx.query_row(
        "SELECT CASE WHEN length(CAST(payload AS BLOB))<=?2 THEN payload END FROM axis_archive_matches WHERE number=?1",
        [number,MAX_MATCH],|r|r.get(0),
    ).optional()?;
    let Some(raw) = raw else {
        return Ok(UploadRoster::Missing);
    };
    let json: Value = serde_json::from_str(&raw)?;
    if json["number"].as_i64() != Some(number) {
        return Ok(UploadRoster::Missing);
    }
    let Some(mut found) = roster(&json, number) else {
        return Ok(UploadRoster::Unsupported);
    };
    let links = linked_aids(&tx, &found)?;
    tx.commit()?;
    if !links.is_empty()
        && let Ok(db) = open(players)
    {
        let _ = names(&db, &links, &mut found);
    }
    Ok(UploadRoster::Found(serde_json::to_value(found)?))
}

fn requested(raw: &str) -> Option<i64> {
    let mut matches = url::form_urlencoded::parse(raw.as_bytes()).filter(|(k, _)| k == "match");
    let (_, n) = matches.next()?;
    if matches.next().is_some() {
        return None;
    }
    positive(&n, 9, 999_999_999)
}
async fn route(
    State(state): State<Arc<ContextState>>,
    RawQuery(raw): RawQuery,
    headers: HeaderMap,
) -> Response {
    let Some(sub) = state
        .key
        .as_ref()
        .and_then(|key| session_subject(key, &headers, crate::now_ms()))
    else {
        return private(StatusCode::UNAUTHORIZED, json!({"error":"Unauthorized"}));
    };
    let admin = state.admin.as_deref() == Some(&sub);
    let Ok(permit) = state.pending.clone().try_acquire_owned() else {
        let (code, body) = unavailable();
        return private(code, body);
    };
    let work = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        prepare(
            &state,
            &sub,
            admin,
            requested(raw.as_deref().unwrap_or_default()),
        )
        .ok()
    });
    let (status, value) = tokio::time::timeout(Duration::from_secs(3), work)
        .await
        .ok()
        .and_then(Result::ok)
        .flatten()
        .unwrap_or_else(unavailable);
    private(status, value)
}
pub(crate) fn router() -> Router {
    let path = |key, default: &str| {
        env::var_os(key)
            .filter(|p| !p.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(default))
    };
    Router::new()
        .route(
            "/api/admin/axis-league/ocr-context",
            get(route)
                .options(http::options)
                .fallback(http::method_not_allowed),
        )
        .route("/api/admin/axis-league/ocr-context/", any(http::trailing))
        .route(
            "/api/admin/axis-league/match-review",
            get(review::route)
                .options(http::options)
                .fallback(http::method_not_allowed),
        )
        .route("/api/admin/axis-league/match-review/", any(http::trailing))
        .with_state(Arc::new(ContextState {
            archive: path("ADMIN_ANALYTICS_SQLITE_PATH", "/data/admin-analytics.db"),
            players: path("SQLITE_PATH", "/data/players.db"),
            key: signing_key(env::var("NODE_ENV").as_deref() == Ok("production")),
            admin: env::var("ADMIN_GOOGLE_SUB").ok().filter(|v| !v.is_empty()),
            pending: Arc::new(Semaphore::new(4)),
        }))
}
