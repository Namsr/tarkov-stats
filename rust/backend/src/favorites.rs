mod stats;

use crate::{
    arena::Limiter,
    auth_callback::{cookie, signing_key},
    auth_me::verify,
    config, http,
    seasonal_capture_drain::Drain,
};
use axum::{
    Json, Router,
    body::to_bytes,
    extract::{Request, State},
    http::{HeaderValue, Method, StatusCode},
    response::{IntoResponse, Response},
    routing::{any, get},
};
use ring::hmac;
use rusqlite::{Connection, OpenFlags, OptionalExtension, TransactionBehavior, params};
use serde::Serialize;
use serde_json::{Value, json};
use std::{
    env,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::Semaphore;

const LIMIT: i64 = 50;
const PERSISTENT: &str = "persistent";
const ADD: &str = "INSERT OR IGNORE INTO favorites
    (user_sub,mode,cycle_id,aid,nickname,note,is_main,created_at)
    SELECT ?1,?2,?3,?4,?5,?6,0,?7
    WHERE NOT EXISTS (SELECT 1 FROM favorites WHERE user_sub=?1 AND aid=?4)
    AND (SELECT COUNT(*) FROM favorites WHERE user_sub=?1) < ?8";
const MAIN: &str = "UPDATE favorites SET is_main = CASE WHEN aid=?1 THEN 1 ELSE 0 END
    WHERE user_sub=?2 AND EXISTS (SELECT 1 FROM favorites WHERE user_sub=?2 AND aid=?1)";
const COLUMNS: &str = "SELECT mode,cycle_id,aid,nickname,note,is_main,created_at FROM favorites";

struct Favorites {
    db: PathBuf,
    key: Option<hmac::Key>,
    trusted: String,
    rate: Mutex<Limiter>,
    pending: Arc<Semaphore>,
    writes: Drain,
    stats: Option<stats::Enrichment>,
}
#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct Favorite {
    mode: String,
    cycle_id: String,
    aid: i64,
    nickname: Option<String>,
    note: Option<String>,
    is_main: bool,
    created_at: i64,
}
struct Identity {
    mode: String,
    cycle: String,
}
enum Scope {
    All,
    Mode(Identity),
    Invalid,
}
enum Operation {
    List(Scope),
    Add {
        aid: i64,
        nick: Option<String>,
        note: Option<String>,
        identity: Identity,
        at: i64,
    },
    Remove {
        aid: i64,
    },
    Update {
        aid: i64,
        main: bool,
        note: Option<Option<String>>,
    },
}

fn response(status: StatusCode, data: Value) -> Response {
    let mut res = (status, Json(data)).into_response();
    res.headers_mut()
        .insert("cache-control", HeaderValue::from_static("no-store"));
    res
}
fn error(status: StatusCode, name: &'static str) -> Response {
    response(status, json!({"error":name}))
}
fn unavailable() -> Response {
    error(StatusCode::SERVICE_UNAVAILABLE, "Storage unavailable")
}
fn ok() -> Response {
    response(StatusCode::OK, json!({"ok":true}))
}
fn identity(mode: Option<&str>, cycle: Option<&str>) -> Option<Identity> {
    let mode = mode.filter(|value| !value.is_empty()).unwrap_or("regular");
    if !matches!(mode, "regular" | "pve" | "arena" | "seasonal") {
        return None;
    }
    let cycle = match cycle.filter(|v| !v.is_empty()) {
        Some(value) => config::cycle(value)?,
        None => PERSISTENT.to_owned(),
    };
    if (mode == "seasonal") == (cycle == PERSISTENT) {
        return None;
    }
    Some(Identity {
        mode: mode.to_owned(),
        cycle,
    })
}
fn text(body: &Value, key: &str) -> Option<String> {
    let value = body.get(key)?.as_str()?;
    let limit = if key == "note" { 120 } else { 32 };
    let value: Vec<_> = config::trim(value).encode_utf16().take(limit).collect();
    (!value.is_empty()).then(|| String::from_utf16_lossy(&value))
}
fn aid(body: &Value) -> Option<i64> {
    let value = body.get("aid")?;
    if let Some(raw) = value.as_str() {
        return config::player_id(raw);
    }
    value
        .as_f64()
        .filter(|value| value.fract() == 0.0 && (1.0..1_000_000_000_000_000.0).contains(value))
        .map(|value| value as i64)
}
fn scope(query: &std::collections::HashMap<String, String>) -> Scope {
    if query.get("all").is_some_and(|v| v == "1") {
        Scope::All
    } else {
        identity(
            query.get("mode").map(String::as_str),
            query.get("cycle").map(String::as_str),
        )
        .map_or(Scope::Invalid, Scope::Mode)
    }
}
async fn parse(request: Request, at: i64) -> Result<Operation, (&'static str, StatusCode)> {
    let invalid = |reason| (reason, StatusCode::BAD_REQUEST);
    match *request.method() {
        Method::GET | Method::HEAD => {
            let query = config::query(request.uri().query().unwrap_or_default());
            Ok(Operation::List(scope(&query)))
        }
        Method::DELETE => {
            let query = config::query(request.uri().query().unwrap_or_default());
            let aid = query
                .get("aid")
                .and_then(|value| config::player_id(value))
                .ok_or_else(|| invalid("Invalid account ID"))?;
            Ok(Operation::Remove { aid })
        }
        Method::POST | Method::PATCH => {
            let add = *request.method() == Method::POST;
            let bytes =
                tokio::time::timeout(Duration::from_secs(2), to_bytes(request.into_body(), 8192))
                    .await
                    .ok()
                    .and_then(Result::ok)
                    .ok_or_else(|| invalid("Invalid body"))?;
            let text_body =
                String::from_utf8_lossy(bytes.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(&bytes));
            let body: Value =
                serde_json::from_str(&text_body).map_err(|_| invalid("Invalid body"))?;
            if !body.is_object() {
                return Err(invalid("Invalid body"));
            }
            let aid = aid(&body).ok_or_else(|| invalid("Invalid account ID"))?;
            if add {
                let read = |key| match body.get(key) {
                    None | Some(Value::Null) => Ok(None),
                    Some(Value::String(value)) => Ok(Some(value.as_str())),
                    _ => Err(invalid("Invalid favorite identity")),
                };
                let identity = identity(read("mode")?, read("cycle")?)
                    .ok_or_else(|| invalid("Invalid favorite identity"))?;
                Ok(Operation::Add {
                    aid,
                    nick: text(&body, "nickname"),
                    note: text(&body, "note"),
                    identity,
                    at,
                })
            } else {
                Ok(Operation::Update {
                    aid,
                    main: body["main"] == Value::Bool(true),
                    note: body.get("note").map(|_| text(&body, "note")),
                })
            }
        }
        _ => Err(("Unsupported method", StatusCode::METHOD_NOT_ALLOWED)),
    }
}
fn open(path: &Path, write: bool) -> rusqlite::Result<Connection> {
    let access = if write {
        OpenFlags::SQLITE_OPEN_READ_WRITE
    } else {
        OpenFlags::SQLITE_OPEN_READ_ONLY
    };
    let db = Connection::open_with_flags(path, access | OpenFlags::SQLITE_OPEN_NO_MUTEX)?;
    db.busy_timeout(Duration::from_millis(150))?;
    let current: bool = db.query_row(
        "SELECT COUNT(*)=2 AND SUM((name='user_sub' AND pk=1) OR (name='aid' AND pk=2))=2
         FROM pragma_table_info('favorites') WHERE pk>0",
        [],
        |row| row.get(0),
    )?;
    if current {
        Ok(db)
    } else {
        Err(rusqlite::Error::InvalidQuery)
    }
}

fn read_rows(db: &Connection, sub: &str, scope: Scope) -> rusqlite::Result<Vec<Favorite>> {
    let order = " ORDER BY (is_main=1) DESC, created_at DESC, aid ASC";
    let all = format!("{COLUMNS} WHERE user_sub=?1{order}");
    let selected = format!("{COLUMNS} WHERE user_sub=?1 AND mode=?2 AND cycle_id=?3{order}");
    let row = |r: &rusqlite::Row<'_>| -> rusqlite::Result<Favorite> {
        Ok(Favorite {
            mode: r.get(0)?,
            cycle_id: r.get(1)?,
            aid: r.get(2)?,
            nickname: r.get::<_, Option<String>>(3)?.filter(|v| !v.is_empty()),
            note: r.get::<_, Option<String>>(4)?.filter(|v| !v.is_empty()),
            is_main: r.get::<_, i64>(5)? == 1,
            created_at: r.get(6)?,
        })
    };
    let mut rows = match scope {
        Scope::All => db
            .prepare(&all)?
            .query_map([sub], row)?
            .collect::<rusqlite::Result<Vec<_>>>()?,
        Scope::Mode(identity) => db
            .prepare(&selected)?
            .query_map(params![sub, identity.mode, identity.cycle], row)?
            .collect::<rusqlite::Result<Vec<_>>>()?,
        Scope::Invalid => return Err(rusqlite::Error::InvalidQuery),
    };
    let mut has_main = false;
    for entry in &mut rows {
        if entry.is_main {
            entry.is_main = !has_main;
            has_main = true;
        }
    }
    Ok(rows)
}
fn list(db: &Connection, sub: &str, scope: Scope) -> rusqlite::Result<Response> {
    if matches!(scope, Scope::Invalid) {
        return Ok(error(StatusCode::BAD_REQUEST, "Invalid favorite identity"));
    }
    let rows = read_rows(db, sub, scope)?;
    Ok(response(
        StatusCode::OK,
        json!({"favorites":rows,"authenticated":true}),
    ))
}
fn work(path: &Path, sub: &str, operation: Operation) -> rusqlite::Result<Response> {
    let mut db = open(path, !matches!(operation, Operation::List(_)))?;
    match operation {
        Operation::List(scope) => list(&db, sub, scope),
        Operation::Add {
            aid,
            nick,
            note,
            identity,
            at,
        } => {
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let changed = tx.execute(
                ADD,
                params![
                    sub,
                    identity.mode,
                    identity.cycle,
                    aid,
                    nick,
                    note,
                    at,
                    LIMIT
                ],
            )?;
            let result = if changed == 1 {
                response(StatusCode::CREATED, json!({"ok":true}))
            } else {
                let exists = tx
                    .query_row(
                        "SELECT 1 FROM favorites WHERE user_sub=?1 AND aid=?2",
                        params![sub, aid],
                        |_| Ok(()),
                    )
                    .optional()?
                    .is_some();
                if exists {
                    response(StatusCode::OK, json!({"ok":true,"already":true}))
                } else {
                    let count: i64 = tx.query_row(
                        "SELECT COUNT(*) FROM favorites WHERE user_sub=?1",
                        [sub],
                        |r| r.get(0),
                    )?;
                    if count < LIMIT {
                        return Err(rusqlite::Error::InvalidQuery);
                    }
                    error(StatusCode::CONFLICT, "limit")
                }
            };
            tx.commit()?;
            Ok(result)
        }
        Operation::Remove { aid } => {
            db.execute(
                "DELETE FROM favorites WHERE user_sub=?1 AND aid=?2",
                params![sub, aid],
            )?;
            Ok(ok())
        }
        Operation::Update { aid, main, note } => {
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            if main && tx.execute(MAIN, params![aid, sub])? == 0 {
                return Ok(error(StatusCode::NOT_FOUND, "Favorite not found"));
            }
            if let Some(note) = note
                && tx.execute(
                    "UPDATE favorites SET note=?1 WHERE user_sub=?2 AND aid=?3",
                    params![note, sub, aid],
                )? == 0
            {
                return Ok(error(StatusCode::NOT_FOUND, "Favorite not found"));
            }
            tx.commit()?;
            Ok(ok())
        }
    }
}

async fn route(State(state): State<Arc<Favorites>>, request: Request) -> Response {
    let now = crate::now_ms();
    let ip = request
        .headers()
        .get(&state.trusted)
        .and_then(|header| header.to_str().ok())
        .map(config::trim)
        .filter(|ip| !ip.is_empty() && ip.len() <= 128)
        .unwrap_or("unknown");
    if !state.rate.lock().unwrap().allow_max(ip, now, 30) {
        return error(StatusCode::TOO_MANY_REQUESTS, "Rate limit exceeded");
    }
    let sub = state.key.as_ref().and_then(|key| {
        let session = cookie(request.headers(), "session")?;
        verify(key, &session, now / 1000).map(|user| user.sub)
    });
    let Some(sub) = sub else {
        return if matches!(*request.method(), Method::GET | Method::HEAD) {
            response(
                StatusCode::OK,
                json!({"favorites":[],"authenticated":false}),
            )
        } else {
            error(StatusCode::UNAUTHORIZED, "Unauthorized")
        };
    };
    let operation = match parse(request, now).await {
        Ok(op) => op,
        Err((name, status)) => return error(status, name),
    };
    let Ok(permit) = state.pending.clone().try_acquire_owned() else {
        return unavailable();
    };
    let reading = matches!(operation, Operation::List(_));
    let writes = state.writes.clone();
    let run = move || {
        let _permit = permit;
        work(&state.db, &sub, operation)
    };
    let result = if reading {
        tokio::task::spawn_blocking(run).await.ok()
    } else {
        let Some(reply) = writes.spawn(move |send| {
            let result = run();
            let complete = result.is_ok();
            let _ = send.send(result);
            complete
        }) else {
            return unavailable();
        };
        reply.await.ok()
    };
    result.and_then(Result::ok).unwrap_or_else(unavailable)
}
async fn options() -> Response {
    let mut res = StatusCode::NO_CONTENT.into_response();
    res.headers_mut().insert(
        "allow",
        HeaderValue::from_static("DELETE, GET, HEAD, OPTIONS, PATCH, POST"),
    );
    res
}
pub(crate) fn capture_drain() -> Option<Drain> {
    (env::var("RUST_FAVORITE_STATS_API_ENABLED").as_deref() == Ok("true")).then(Drain::new)
}

pub(crate) fn router(capture: Option<Drain>, writes: Drain) -> Router {
    let db = env::var_os("SQLITE_PATH")
        .filter(|p| !p.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/data/players.db"));
    let state = Favorites {
        db,
        key: signing_key(env::var("NODE_ENV").as_deref() == Ok("production")),
        trusted: config::trusted_ip_header(env::var("TRUSTED_IP_HEADER").ok().as_deref()),
        rate: Mutex::default(),
        pending: Arc::new(Semaphore::new(8)),
        writes,
        stats: capture.map(stats::Enrichment::new),
    };
    let mut routes = Router::new()
        .route(
            "/api/favorites",
            get(route)
                .post(route)
                .patch(route)
                .delete(route)
                .options(options)
                .fallback(http::method_not_allowed),
        )
        .route("/api/favorites/", any(http::trailing));
    if state.stats.is_some() {
        routes = routes
            .route(
                "/api/favorites/stats",
                get(stats::respond)
                    .options(http::options)
                    .fallback(http::method_not_allowed),
            )
            .route("/api/favorites/stats/", any(http::trailing));
    }
    routes.with_state(Arc::new(state))
}
