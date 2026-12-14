use crate::{
    admin_access::{self, AdminAuth},
    arena, config, http, showcase,
};
use axum::{
    Router,
    body::to_bytes,
    extract::{Request, State},
    http::{
        HeaderMap, HeaderValue, Method, StatusCode,
        header::{HOST, ORIGIN},
    },
    response::Response,
    routing::{any, get},
};
use rusqlite::{Connection, OpenFlags, OptionalExtension, TransactionBehavior, params};
use serde::Serialize;
use serde_json::{Value, json};
use std::{collections::HashSet, env, path::PathBuf, sync::Arc, time::Duration};
use tokio::sync::Semaphore;
use url::{Origin, Url};

const LIMIT: i64 = 20;
const UNAVAILABLE: &str = "Showcase failed";

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Group {
    id: i64,
    name: String,
    is_active: bool,
    mode: String,
    created_at: i64,
    updated_at: i64,
    items: Vec<Item>,
}
#[derive(Serialize)]
struct Item {
    aid: i64,
    nickname: Option<String>,
    enabled: bool,
    sort: i64,
}
struct StateData {
    auth: AdminAuth,
    path: PathBuf,
    origin: Option<Origin>,
    pending: Arc<Semaphore>,
}
#[derive(Debug)]
enum Failure {
    Invalid(&'static str),
    Storage(rusqlite::Error),
}
impl From<rusqlite::Error> for Failure {
    fn from(error: rusqlite::Error) -> Self {
        Self::Storage(error)
    }
}
type Result<T> = std::result::Result<T, Failure>;

enum Edit {
    Create(String, &'static str),
    Rename(i64, String),
    Mode(i64, &'static str),
    Activate(i64),
    Delete(i64),
    Add(i64, i64, Option<String>),
    Remove(i64, i64),
    Update(i64, i64, Option<bool>, Option<Option<String>>),
    Reorder(i64, Vec<i64>),
}
fn mode(input: &str) -> Option<&'static str> {
    match input {
        "regular" => Some("regular"),
        "pve" => Some("pve"),
        "seasonal" => Some("seasonal"),
        "arena" => Some("arena"),
        _ => None,
    }
}
fn invalid() -> Failure {
    Failure::Invalid("Invalid showcase request")
}
fn id(value: &Value, error: &'static str) -> Result<i64> {
    let n = value
        .as_f64()
        .filter(|n| {
            n.fract() == 0.0 && (-9_007_199_254_740_991.0..=9_007_199_254_740_991.0).contains(n)
        })
        .ok_or_else(invalid)?;
    if n <= 0.0 {
        return Err(Failure::Invalid(error));
    }
    Ok(n as i64)
}
fn name(value: &Value) -> Result<String> {
    let text = config::trim(value.as_str().ok_or_else(invalid)?);
    if text.is_empty() {
        return Err(Failure::Invalid("name is required"));
    }
    if text.encode_utf16().count() > 80 {
        return Err(Failure::Invalid("name is too long"));
    }
    Ok(text.into())
}
fn nickname(value: &Value) -> Result<Option<String>> {
    if value.is_null() {
        return Ok(None);
    }
    let text = config::trim(value.as_str().ok_or_else(invalid)?);
    if text.encode_utf16().count() > 64 {
        return Err(Failure::Invalid("nickname is too long"));
    }
    Ok((!text.is_empty()).then(|| text.into()))
}
fn edit(body: &Value) -> Result<Edit> {
    let _ = body.as_object().ok_or_else(invalid)?;
    let group = || id(&body["groupId"], "invalid group");
    let row_id = || id(&body["id"], "invalid group");
    let aid = || id(&body["aid"], "invalid aid");
    Ok(match body["action"].as_str().ok_or_else(invalid)? {
        "create_group" => {
            let value = &body["mode"];
            if !value.is_null() && !value.is_string() {
                return Err(invalid());
            }
            Edit::Create(
                name(&body["name"])?,
                value.as_str().and_then(mode).unwrap_or("regular"),
            )
        }
        "rename_group" => Edit::Rename(row_id()?, name(&body["name"])?),
        "set_group_mode" => Edit::Mode(
            row_id()?,
            mode(body["mode"].as_str().ok_or_else(invalid)?)
                .ok_or(Failure::Invalid("invalid mode"))?,
        ),
        "set_active" => Edit::Activate(row_id()?),
        "delete_group" => Edit::Delete(row_id()?),
        "add_item" => Edit::Add(group()?, aid()?, nickname(&body["nickname"])?),
        "remove_item" => Edit::Remove(group()?, aid()?),
        "update_item" => Edit::Update(
            group()?,
            aid()?,
            body.get("enabled")
                .map(|v| v.as_bool().ok_or_else(invalid))
                .transpose()?,
            body.get("nickname").map(nickname).transpose()?,
        ),
        "reorder" => {
            let raw = body["aids"].as_array().ok_or_else(invalid)?;
            if raw.len() > LIMIT as usize {
                return Err(Failure::Invalid("invalid order"));
            }
            let ordered = raw
                .iter()
                .map(|value| {
                    let number = value
                        .as_f64()
                        .or_else(|| value.as_str().and_then(arena::number))
                        .filter(|n| {
                            n.fract() == 0.0 && (1.0..=9_007_199_254_740_991.0).contains(n)
                        });
                    number
                        .map(|n| n as i64)
                        .ok_or(Failure::Invalid("invalid order"))
                })
                .collect::<Result<_>>()?;
            Edit::Reorder(group()?, ordered)
        }
        _ => return Err(invalid()),
    })
}
fn mode_column(tx: &Connection) -> rusqlite::Result<&'static str> {
    let has = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('home_showcase_groups') WHERE name='mode')",
        [],
        |row| row.get::<_, bool>(0),
    )?;
    Ok(if has { "mode" } else { "'regular'" })
}
fn groups(tx: &Connection, mode_column: &str) -> rusqlite::Result<Vec<Group>> {
    let sql = format!(
        "SELECT id,name,is_active,{mode_column},created_at,updated_at FROM home_showcase_groups ORDER BY id"
    );
    let mut statement = tx.prepare(&sql)?;
    let mut entries = statement
        .query_map([], |r| {
            let raw = r.get::<_, String>(3)?;
            Ok(Group {
                id: r.get(0)?,
                name: r.get(1)?,
                is_active: r.get::<_, i64>(2)? == 1,
                mode: mode(&raw).unwrap_or("regular").into(),
                created_at: r.get(4)?,
                updated_at: r.get(5)?,
                items: vec![],
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut items=tx.prepare("SELECT aid,nickname,enabled,sort FROM home_showcase_items WHERE group_id=?1 ORDER BY sort,aid")?;
    for group in &mut entries {
        group.items = items
            .query_map([group.id], |r| {
                Ok(Item {
                    aid: r.get(0)?,
                    nickname: r.get(1)?,
                    enabled: r.get::<_, i64>(2)? == 1,
                    sort: r.get(3)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
    }
    Ok(entries)
}
fn touch(db: &Connection, id: i64, now: i64) -> rusqlite::Result<()> {
    db.execute(
        "UPDATE home_showcase_groups SET updated_at=?2 WHERE id=?1",
        params![id, now],
    )?;
    Ok(())
}
fn apply(db: &Connection, operation: Edit, now: i64) -> Result<Value> {
    let before = groups(db, "mode")?;
    let find = |id| {
        before
            .iter()
            .find(|row| row.id == id)
            .ok_or(Failure::Invalid("group not found"))
    };
    let new_id = match operation {
        Edit::Create(name, mode) => {
            if before.len() >= LIMIT as usize {
                return Err(Failure::Invalid("too many groups"));
            }
            db.execute("INSERT INTO home_showcase_groups(name,is_active,mode,created_at,updated_at) VALUES(?1,?2,?3,?4,?4)",
                params![name,before.is_empty(),mode,now])?;
            Some(db.last_insert_rowid())
        }
        Edit::Rename(id, name) => {
            find(id)?;
            db.execute(
                "UPDATE home_showcase_groups SET name=?2,updated_at=?3 WHERE id=?1",
                params![id, name, now],
            )?;
            Some(id)
        }
        Edit::Mode(id, mode) => {
            find(id)?;
            db.execute(
                "UPDATE home_showcase_groups SET mode=?2,updated_at=?3 WHERE id=?1",
                params![id, mode, now],
            )?;
            Some(id)
        }
        Edit::Activate(id) => {
            find(id)?;
            db.execute(
                "UPDATE home_showcase_groups SET is_active=0 WHERE is_active!=0",
                [],
            )?;
            db.execute(
                "UPDATE home_showcase_groups SET is_active=1,updated_at=?2 WHERE id=?1",
                params![id, now],
            )?;
            None
        }
        Edit::Delete(id) => {
            let active = find(id)?.is_active;
            db.execute("DELETE FROM home_showcase_items WHERE group_id=?1", [id])?;
            db.execute("DELETE FROM home_showcase_groups WHERE id=?1", [id])?;
            if active {
                db.execute(
                    "UPDATE home_showcase_groups SET is_active=1,updated_at=?1
                    WHERE id=(SELECT MIN(id) FROM home_showcase_groups)",
                    [now],
                )?;
            }
            None
        }
        Edit::Add(group, aid, nick) => {
            let old = find(group)?;
            if old.items.len() >= LIMIT as usize {
                return Err(Failure::Invalid("group is full"));
            }
            if old.items.iter().any(|entry| entry.aid == aid) {
                return Err(Failure::Invalid("already in group"));
            }
            db.execute("INSERT INTO home_showcase_items(group_id,aid,sort,enabled,nickname,added_at)
                VALUES(?1,?2,(SELECT COALESCE(MAX(sort),-1)+1 FROM home_showcase_items WHERE group_id=?1),1,?3,?4)",
                params![group,aid,nick,now])?;
            touch(db, group, now)?;
            Some(group)
        }
        Edit::Remove(group, aid) => {
            find(group)?;
            db.execute(
                "DELETE FROM home_showcase_items WHERE group_id=?1 AND aid=?2",
                params![group, aid],
            )?;
            touch(db, group, now)?;
            Some(group)
        }
        Edit::Update(group, aid, enabled, nick) => {
            let item = find(group)?
                .items
                .iter()
                .find(|entry| entry.aid == aid)
                .ok_or(Failure::Invalid("item not found"))?;
            db.execute("UPDATE home_showcase_items SET enabled=?3,nickname=?4 WHERE group_id=?1 AND aid=?2",
                params![group,aid,enabled.unwrap_or(item.enabled),nick.unwrap_or_else(||item.nickname.clone())])?;
            touch(db, group, now)?;
            Some(group)
        }
        Edit::Reorder(group, ordered) => {
            let old = find(group)?;
            let ordered_set = ordered.iter().copied().collect::<HashSet<_>>();
            if ordered.len() != old.items.len()
                || ordered.len() != ordered_set.len()
                || old
                    .items
                    .iter()
                    .any(|item| !ordered_set.contains(&item.aid))
            {
                return Err(Failure::Invalid("invalid order"));
            }
            let mut statement =
                db.prepare("UPDATE home_showcase_items SET sort=?3 WHERE group_id=?1 AND aid=?2")?;
            for (sort, aid) in ordered.into_iter().enumerate() {
                statement.execute(params![group, aid, sort as i64])?;
            }
            touch(db, group, now)?;
            Some(group)
        }
    };
    let saved = groups(db, "mode")?;
    Ok(if let Some(id) = new_id {
        json!({"ok":true,"group":saved.iter().find(|group|group.id==id),"groups":saved})
    } else {
        json!({"ok":true,"groups":saved})
    })
}
pub(crate) fn normalized_origin(raw: &str) -> Option<Origin> {
    let url = Url::parse(raw).ok()?;
    (matches!(url.scheme(), "http" | "https")
        && url.username().is_empty()
        && url.password().is_none()
        && url.path() == "/"
        && url.query().is_none()
        && url.fragment().is_none())
    .then(|| url.origin())
}
pub(crate) fn allowed_origin(headers: &HeaderMap, configured: Option<&Origin>) -> bool {
    let origin = headers
        .get(ORIGIN)
        .and_then(|value| value.to_str().ok())
        .and_then(normalized_origin);
    let Some(origin) = origin else {
        return false;
    };
    if configured == Some(&origin) {
        return true;
    }
    // Preserve the existing configured origin and apex rules. The two
    // public www aliases are also served by Caddy; accept each new alias only
    // for a same-host browser mutation, never from forwarded headers.
    let Origin::Tuple(scheme, host, 443) = origin else {
        return false;
    };
    if scheme != "https" {
        return false;
    }
    let host = host.to_string();
    match host.as_str() {
        "tarkovstats.online" | "tarkovstats.ru" => true,
        "www.tarkovstats.online" | "www.tarkovstats.ru" => {
            let mut authorities = headers.get_all(HOST).iter();
            headers.get_all(ORIGIN).iter().count() == 1
                && authorities
                    .next()
                    .and_then(|value| value.to_str().ok())
                    .is_some_and(|authority| {
                        authority
                            .strip_suffix(":443")
                            .unwrap_or(authority)
                            .eq_ignore_ascii_case(&host)
                    })
                && authorities.next().is_none()
        }
        _ => false,
    }
}
pub(crate) fn private(status: StatusCode, data: Value) -> Response {
    let mut res = admin_access::respond(status, data);
    res.headers_mut()
        .insert("referrer-policy", HeaderValue::from_static("no-referrer"));
    res
}
fn err(status: StatusCode, message: &str) -> Response {
    private(status, json!({"error":message}))
}
fn read(state: &StateData) -> rusqlite::Result<Option<Value>> {
    let mut db = Connection::open_with_flags(
        &state.path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    db.busy_timeout(Duration::from_millis(250))?;
    let tx = db.transaction()?;
    let has = tx
        .query_row(
            "SELECT 1 FROM sqlite_schema WHERE type='table' AND name='home_showcase_groups'",
            [],
            |row| row.get::<_, i64>(0),
        )
        .optional()?;
    if has.is_none() {
        return Ok(None);
    }
    let result = json!({"groups":groups(&tx,mode_column(&tx)?)?,"available":true});
    tx.commit()?;
    Ok(Some(result))
}
fn write(state: &StateData, op: Edit, now: i64) -> Result<Value> {
    let mut db = Connection::open(&state.path)?;
    db.busy_timeout(Duration::from_millis(250))?;
    db.execute_batch("PRAGMA foreign_keys=ON")?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    showcase::initialize(&tx)?;
    let value = apply(&tx, op, now)?;
    tx.commit()?;
    Ok(value)
}
async fn route(State(state): State<Arc<StateData>>, req: Request) -> Response {
    let now = crate::now_ms();
    if let Err(status) = state.auth.require(req.headers(), now) {
        let message = if req.method() == Method::POST {
            if status == StatusCode::UNAUTHORIZED {
                "Unauthorized"
            } else {
                "Forbidden"
            }
        } else {
            "admin_access_denied"
        };
        return err(status, message);
    }
    let editing = req.method() == Method::POST;
    let operation = if editing {
        let json_content = req
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.split(';').next())
            .is_some_and(|v| v.trim().eq_ignore_ascii_case("application/json"));
        if !json_content {
            return err(
                StatusCode::UNSUPPORTED_MEDIA_TYPE,
                "Content-Type must be application/json",
            );
        }
        if !allowed_origin(req.headers(), state.origin.as_ref()) {
            return err(StatusCode::FORBIDDEN, "Invalid origin");
        }
        let parsed =
            tokio::time::timeout(Duration::from_secs(2), to_bytes(req.into_body(), 32 * 1024))
                .await
                .ok()
                .and_then(std::result::Result::ok)
                .and_then(|bytes| {
                    serde_json::from_slice::<Value>(
                        bytes.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(&bytes),
                    )
                    .ok()
                });
        match parsed.as_ref().map_or_else(|| Err(invalid()), edit) {
            Ok(command) => Some(command),
            Err(Failure::Invalid(message)) => return err(StatusCode::BAD_REQUEST, message),
            Err(Failure::Storage(_)) => return err(StatusCode::SERVICE_UNAVAILABLE, UNAVAILABLE),
        }
    } else {
        None
    };
    let Ok(permit) = state.pending.clone().try_acquire_owned() else {
        return err(StatusCode::SERVICE_UNAVAILABLE, UNAVAILABLE);
    };
    let task = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        match operation {
            Some(op) => write(&state, op, now),
            None => match read(&state) {
                Ok(Some(data)) => Ok(data),
                Ok(None) => Ok(json!({"groups":[],"available":true})),
                Err(rusqlite::Error::SqliteFailure(code, _))
                    if code.code == rusqlite::ErrorCode::CannotOpen =>
                {
                    Ok(json!({"groups":[],"available":false}))
                }
                Err(error) => Err(error.into()),
            },
        }
    })
    .await;
    match task {
        Ok(Ok(value)) => private(StatusCode::OK, value),
        Ok(Err(Failure::Invalid(message))) => err(StatusCode::BAD_REQUEST, message),
        Ok(Err(Failure::Storage(error))) => {
            eprintln!(
                "admin showcase SQLite operation failed: {:?}",
                error.sqlite_error_code()
            );
            err(StatusCode::SERVICE_UNAVAILABLE, UNAVAILABLE)
        }
        _ => err(StatusCode::SERVICE_UNAVAILABLE, UNAVAILABLE),
    }
}
async fn options() -> Response {
    use axum::response::IntoResponse;
    let mut res = StatusCode::NO_CONTENT.into_response();
    res.headers_mut().insert(
        "allow",
        HeaderValue::from_static("GET, HEAD, OPTIONS, POST"),
    );
    res
}
pub(crate) fn configured_origin() -> Option<Origin> {
    env::var("PUBLIC_BASE_URL").ok().and_then(|v| {
        Url::parse(&v)
            .ok()
            .and_then(|url| normalized_origin(&url.origin().ascii_serialization()))
    })
}
pub(crate) fn router() -> Router {
    let origin = configured_origin();
    let path = env::var_os("ADMIN_ANALYTICS_SQLITE_PATH")
        .filter(|p| !p.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/data/admin-analytics.db"));
    Router::new()
        .route(
            "/api/admin/showcase",
            get(route)
                .post(route)
                .options(options)
                .fallback(http::method_not_allowed),
        )
        .route("/api/admin/showcase/", any(http::trailing))
        .with_state(Arc::new(StateData {
            auth: AdminAuth::new(),
            path,
            origin,
            pending: Arc::new(Semaphore::new(4)),
        }))
        .merge(crate::site_support_admin::router())
}

#[cfg(test)]
mod mutation_origins {
    use super::*;

    #[test]
    fn www_mutations_need_the_exact_same_public_host() {
        let mut headers = HeaderMap::new();
        for host in ["www.tarkovstats.online", "www.tarkovstats.ru"] {
            headers.insert(ORIGIN, format!("https://{host}").parse().unwrap());
            headers.insert(HOST, format!("{host}:443").parse().unwrap());
            assert!(allowed_origin(&headers, None));
            headers.insert("x-forwarded-host", HeaderValue::from_str(host).unwrap());
            headers.insert(HOST, HeaderValue::from_static("localhost"));
            assert!(!allowed_origin(&headers, None));
            headers.remove(HOST);
            assert!(!allowed_origin(&headers, None));
            headers.insert(HOST, host.parse().unwrap());
            headers.append(HOST, host.parse().unwrap());
            assert!(!allowed_origin(&headers, None));
            headers.insert(HOST, host.parse().unwrap());
            headers.append(ORIGIN, HeaderValue::from_static("https://example.invalid"));
            assert!(!allowed_origin(&headers, None));
        }
    }

    #[test]
    fn configured_and_apex_policy_are_unchanged() {
        let mut headers = HeaderMap::new();
        headers.insert(HOST, HeaderValue::from_static("localhost"));
        headers.insert(ORIGIN, HeaderValue::from_static("https://tarkovstats.ru"));
        assert!(allowed_origin(&headers, None));
        let configured = normalized_origin("http://127.0.0.1:3080").unwrap();
        headers.insert(ORIGIN, HeaderValue::from_static("http://127.0.0.1:3080"));
        assert!(allowed_origin(&headers, Some(&configured)));
        assert!(!allowed_origin(&headers, None));
        for other in [
            "https://foo.tarkovstats.ru",
            "http://www.tarkovstats.ru",
            "https://www.tarkovstats.ru:444",
            "https://www.tarkovstats.ru/?not-an-origin=1",
        ] {
            headers.insert(HOST, HeaderValue::from_static("www.tarkovstats.ru"));
            headers.insert(ORIGIN, other.parse().unwrap());
            assert!(!allowed_origin(&headers, None));
        }
    }
}
