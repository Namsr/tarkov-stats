use crate::{arena, auth_callback::signing_key, auth_me::session_subject, config, http};
use axum::{
    Json, Router,
    extract::{RawQuery, State},
    http::{HeaderMap, HeaderValue, StatusCode},
    response::{IntoResponse, Response},
    routing::{any, get},
};
use ring::hmac;
use rusqlite::{Connection, OpenFlags, OptionalExtension, params};
use serde::Serialize;
use serde_json::json;
use std::{env, path::PathBuf, sync::Arc, time::Duration};
use tokio::sync::Semaphore;

const MAX_BYTES: i64 = 10 * 1024 * 1024;
struct Photos {
    key: Option<hmac::Key>,
    admin: Option<String>,
    path: PathBuf,
    pending: Arc<Semaphore>,
}
#[derive(Serialize)]
struct PhotoMeta {
    revision: String,
    width: i64,
    height: i64,
}
enum Query {
    Meta(i64),
    Blob(i64, String),
    Invalid,
}
enum ResultBody {
    Meta(i64, Option<PhotoMeta>),
    Blob(i64, Vec<u8>),
    Missing,
    Invalid,
    Forbidden,
}

impl Query {
    fn new(raw: &str) -> Self {
        let q = config::query(raw);
        let id = q
            .get("match")
            .and_then(|value| arena::number(value))
            .filter(|n| n.fract() == 0.0 && (1.0..=9_007_199_254_740_991.0).contains(n));
        let Some(id) = id else { return Self::Invalid };
        if q.get("meta").is_some_and(|s| s == "1") {
            return Self::Meta(id as i64);
        }
        match q.get("v") {
            Some(revision)
                if revision.len() == 64
                    && revision
                        .bytes()
                        .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c)) =>
            {
                Self::Blob(id as i64, revision.clone())
            }
            _ => Self::Invalid,
        }
    }
}
fn enabled(db: &Connection, table: &str) -> rusqlite::Result<bool> {
    db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name=?1)",
        [table],
        |row| row.get(0),
    )
}
fn can_read(db: &Connection, sub: &str) -> rusqlite::Result<bool> {
    // Older databases may have only the legacy editor table. Neither table
    // grants access by email/name, and the same transaction pins the role and bytes.
    if enabled(db, "axis_kda_editors")?
        && db.query_row(
            "SELECT EXISTS(SELECT 1 FROM axis_kda_editors WHERE google_sub=?1)",
            [sub],
            |row| row.get::<_, bool>(0),
        )?
    {
        return Ok(true);
    }
    if !enabled(db, "axis_match_roles")? {
        return Ok(false);
    }
    db.query_row("SELECT EXISTS(SELECT 1 FROM axis_match_roles WHERE google_sub=?1 AND role IN ('player','moderator'))",
        [sub], |row|row.get(0))
}
fn fetch(state: &Photos, sub: &str, query: Query) -> rusqlite::Result<ResultBody> {
    let admin = state.admin.as_deref() == Some(sub);
    if admin && matches!(query, Query::Invalid) {
        return Ok(ResultBody::Invalid);
    }
    let mut db = match Connection::open_with_flags(
        &state.path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    ) {
        Ok(db) => db,
        Err(_) if !admin => return Ok(ResultBody::Forbidden),
        Err(error) => return Err(error),
    };
    db.busy_timeout(Duration::from_millis(100))?;
    let tx = db.transaction()?;
    if !admin && !can_read(&tx, sub).unwrap_or(false) {
        return Ok(ResultBody::Forbidden);
    }
    let result = match query {
        Query::Invalid => ResultBody::Invalid,
        Query::Meta(id) => {
            let meta = tx
                .query_row(
                    "SELECT revision,width,height FROM axis_match_photos WHERE match_number=?1",
                    [id],
                    |row| {
                        Ok(PhotoMeta {
                            revision: row.get(0)?,
                            width: row.get(1)?,
                            height: row.get(2)?,
                        })
                    },
                )
                .optional()?;
            ResultBody::Meta(id, meta)
        }
        Query::Blob(id, revision) => {
            let bounded = |sql: &str| -> rusqlite::Result<Option<Vec<u8>>> {
                tx.query_row(sql, params![id, revision, MAX_BYTES], |row| row.get(0))
                    .optional()
            };
            // CASE avoids reading an oversized BLOB into process memory. A
            // malformed archive record is an error, not a reason to return a different image.
            let archive = if enabled(&tx, "axis_match_submissions")? {
                bounded(
                    "SELECT CASE WHEN length(data) BETWEEN 1 AND ?3 THEN data END
                    FROM axis_match_submissions WHERE match_number=?1 AND photo_revision=?2",
                )?
            } else {
                None
            };
            let data = match archive {
                Some(bytes) => Some(bytes),
                None => bounded(
                    "SELECT CASE WHEN length(data) BETWEEN 1 AND ?3 THEN data END
                    FROM axis_match_photos WHERE match_number=?1 AND revision=?2",
                )?,
            };
            data.map_or(ResultBody::Missing, |data| ResultBody::Blob(id, data))
        }
    };
    tx.commit()?;
    Ok(result)
}
fn no_store(mut resp: Response) -> Response {
    resp.headers_mut()
        .insert("cache-control", HeaderValue::from_static("no-store"));
    resp.headers_mut()
        .insert("x-robots-tag", HeaderValue::from_static("noindex"));
    resp.headers_mut()
        .insert("referrer-policy", HeaderValue::from_static("no-referrer"));
    resp
}
fn error(status: StatusCode, text: &str) -> Response {
    no_store((status, Json(json!({"error":text}))).into_response())
}
fn unavailable() -> Response {
    error(StatusCode::SERVICE_UNAVAILABLE, "photo_unavailable")
}
async fn get_photo(
    State(state): State<Arc<Photos>>,
    RawQuery(raw): RawQuery,
    headers: HeaderMap,
) -> Response {
    let sub = state
        .key
        .as_ref()
        .and_then(|key| session_subject(key, &headers, crate::now_ms()));
    let Some(sub) = sub else {
        return error(StatusCode::UNAUTHORIZED, "Unauthorized");
    };
    let query = Query::new(raw.as_deref().unwrap_or_default());
    let Ok(permit) = state.pending.clone().try_acquire_owned() else {
        return unavailable();
    };
    let result = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        fetch(&state, &sub, query)
    })
    .await;
    match result {
        Ok(Ok(ResultBody::Meta(id, photo))) => {
            no_store(Json(json!({"matchNumber":id,"photo":photo})).into_response())
        }
        Ok(Ok(ResultBody::Blob(id, data))) => {
            let length = data.len();
            let mut out = no_store(data.into_response());
            let h = out.headers_mut();
            h.insert("content-type", HeaderValue::from_static("image/png"));
            h.insert("content-length", HeaderValue::from(length));
            h.insert(
                "content-disposition",
                HeaderValue::from_str(&format!("inline; filename=\"axis-match-{id}.png\""))
                    .unwrap(),
            );
            out
        }
        Ok(Ok(ResultBody::Missing)) => no_store(StatusCode::NOT_FOUND.into_response()),
        Ok(Ok(ResultBody::Invalid)) => error(StatusCode::BAD_REQUEST, "invalid_match_photo"),
        Ok(Ok(ResultBody::Forbidden)) => error(StatusCode::FORBIDDEN, "Forbidden"),
        _ => unavailable(),
    }
}
pub(crate) fn router(production: bool) -> Router {
    Router::new()
        .route(
            "/api/axis-league/match-photo",
            get(get_photo)
                .options(http::options)
                .fallback(http::method_not_allowed),
        )
        .route("/api/axis-league/match-photo/", any(http::trailing))
        .with_state(Arc::new(Photos {
            key: signing_key(production),
            admin: env::var("ADMIN_GOOGLE_SUB").ok().filter(|v| !v.is_empty()),
            path: env::var_os("ADMIN_ANALYTICS_SQLITE_PATH")
                .filter(|p| !p.is_empty())
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from("/data/admin-analytics.db")),
            pending: Arc::new(Semaphore::new(4)),
        }))
}
