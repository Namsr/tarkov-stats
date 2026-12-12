use crate::{
    admin_access::AdminAuth,
    config, http,
    showcase_admin::{allowed_origin, configured_origin, private},
};
use axum::{
    Router,
    body::to_bytes,
    extract::{Request, State},
    http::{HeaderValue, Method, StatusCode},
    response::{IntoResponse, Response},
    routing::{any, get},
};
use rusqlite::{Connection, OpenFlags, OptionalExtension, TransactionBehavior, params};
use serde::Serialize;
use serde_json::{Value, json};
use std::{env, path::PathBuf, sync::Arc, time::Duration};
use tokio::sync::Semaphore;
use url::{Origin, Url};

const SCHEMA: &str = include_str!("support_admin.sql");
const MAX_SAFE: f64 = 9_007_199_254_740_991.0;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Notice {
    id: i64,
    title: String,
    body: String,
    href: Option<String>,
    level: String,
    language: String,
    is_active: bool,
    created_at: i64,
    updated_at: i64,
}
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Goal {
    id: i64,
    collected_rub: i64,
    goal_rub: i64,
    usd_rate: f64,
    is_active: bool,
    updated_at: i64,
}
struct Support {
    auth: AdminAuth,
    origin: Option<Origin>,
    path: PathBuf,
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

#[derive(Default)]
struct NoticePatch {
    title: Option<String>,
    body: Option<String>,
    href: Option<Option<String>>,
    level: Option<&'static str>,
    language: Option<&'static str>,
}
#[derive(Default)]
struct GoalPatch {
    collected: Option<i64>,
    goal: Option<i64>,
    rate: Option<f64>,
}
enum Edit {
    NewNotice(NoticePatch),
    UpdateNotice(i64, NoticePatch),
    ActiveNotice(i64, bool),
    DeleteNotice(i64),
    NewGoal(GoalPatch),
    UpdateGoal(i64, GoalPatch),
    ActiveGoal(i64),
    DeleteGoal(i64),
}
fn invalid() -> Failure {
    Failure::Invalid("Invalid support request")
}
fn id(value: &Value) -> Result<i64> {
    let n = value
        .as_f64()
        .filter(|n| n.fract() == 0.0 && (-MAX_SAFE..=MAX_SAFE).contains(n))
        .ok_or_else(invalid)?;
    if n <= 0.0 {
        return Err(Failure::Invalid("invalid id"));
    }
    Ok(n as i64)
}
fn enum_level(text: &str) -> Option<&'static str> {
    match text {
        "info" => Some("info"),
        "warn" => Some("warn"),
        "danger" => Some("danger"),
        _ => None,
    }
}
fn enum_language(text: &str) -> Option<&'static str> {
    match text {
        "ru" => Some("ru"),
        "en" => Some("en"),
        "both" => Some("both"),
        _ => None,
    }
}
fn text(value: &Value, max: usize, required: &'static str, over: &'static str) -> Result<String> {
    let value = config::trim(value.as_str().ok_or_else(invalid)?);
    if value.is_empty() {
        return Err(Failure::Invalid(required));
    }
    if value.encode_utf16().count() > max {
        return Err(Failure::Invalid(over));
    }
    Ok(value.into())
}
fn link(value: &Value) -> Result<Option<String>> {
    if value.is_null() {
        return Ok(None);
    }
    let val = config::trim(value.as_str().ok_or_else(invalid)?);
    if val.is_empty() {
        return Ok(None);
    }
    if val.encode_utf16().count() > 300 {
        return Err(Failure::Invalid("link is too long"));
    }
    if val.bytes().any(|b| b.is_ascii_control()) || val.starts_with("//") || val.starts_with("/\\")
    {
        return Err(Failure::Invalid("invalid link"));
    }
    if val.starts_with('/') {
        return Ok(Some(val.into()));
    }
    if !val.starts_with("https://") {
        return Err(Failure::Invalid("link must be a path or an https URL"));
    }
    let url = Url::parse(val).map_err(|_| Failure::Invalid("invalid link"))?;
    if url.host().is_none() || !url.username().is_empty() || url.password().is_some() {
        return Err(Failure::Invalid("invalid link"));
    }
    Ok(Some(val.into()))
}
fn notice(body: &Value, new: bool) -> Result<NoticePatch> {
    let title = body
        .get("title")
        .map(|v| text(v, 120, "title is required", "title is too long"))
        .transpose()?;
    let message = body
        .get("body")
        .map(|v| text(v, 1000, "body is required", "body is too long"))
        .transpose()?;
    if new && (title.is_none() || message.is_none()) {
        return Err(invalid());
    }
    let level = body
        .get("level")
        .map(|v| {
            if v.is_null() && new {
                return Err(Failure::Invalid("invalid level"));
            }
            enum_level(v.as_str().ok_or_else(invalid)?).ok_or(Failure::Invalid("invalid level"))
        })
        .transpose()?;
    let language = body
        .get("language")
        .map(|v| {
            enum_language(v.as_str().ok_or_else(invalid)?)
                .ok_or(Failure::Invalid("invalid notification language"))
        })
        .transpose()?;
    Ok(NoticePatch {
        title,
        body: message,
        href: body.get("href").map(link).transpose()?,
        level,
        language,
    })
}
fn amount(value: &Value, field: &'static str) -> Result<i64> {
    let number = value.as_f64().ok_or_else(invalid)?;
    if !(0.0..=MAX_SAFE).contains(&number) {
        return Err(Failure::Invalid(field));
    }
    Ok(number.round() as i64)
}
fn goal(body: &Value, new: bool) -> Result<GoalPatch> {
    let goal = body
        .get("goalRub")
        .map(|v| amount(v, "invalid goal"))
        .transpose()?;
    let collected = body
        .get("collectedRub")
        .map(|v| amount(v, "invalid collected"))
        .transpose()?;
    if new && (goal.is_none() || collected.is_none()) {
        return Err(invalid());
    }
    if goal == Some(0) {
        return Err(Failure::Invalid("goal must be positive"));
    }
    let rate = match body.get("usdRate") {
        Some(v) if !(new && !v.is_number()) => {
            let value = v.as_f64().ok_or_else(invalid)?;
            if value <= 0.0 || !value.is_finite() {
                return Err(Failure::Invalid("invalid rate"));
            }
            Some(value)
        }
        _ => None,
    };
    Ok(GoalPatch {
        goal,
        collected,
        rate,
    })
}
fn edit(body: &Value) -> Result<Edit> {
    let _ = body.as_object().ok_or_else(invalid)?;
    let row = || id(&body["id"]);
    Ok(match body["action"].as_str().ok_or_else(invalid)? {
        "create_notification" => Edit::NewNotice(notice(body, true)?),
        "update_notification" => Edit::UpdateNotice(row()?, notice(body, false)?),
        "set_notification_active" => {
            Edit::ActiveNotice(row()?, body["active"].as_bool().ok_or_else(invalid)?)
        }
        "delete_notification" => Edit::DeleteNotice(row()?),
        "create_goal" => Edit::NewGoal(goal(body, true)?),
        "update_goal" => Edit::UpdateGoal(row()?, goal(body, false)?),
        "set_goal_active" => Edit::ActiveGoal(row()?),
        "delete_goal" => Edit::DeleteGoal(row()?),
        _ => return Err(invalid()),
    })
}
fn has_table(db: &Connection, name: &str) -> rusqlite::Result<bool> {
    db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name=?1 AND type='table')",
        [name],
        |r| r.get(0),
    )
}
fn has_language(db: &Connection) -> rusqlite::Result<bool> {
    db.query_row("SELECT EXISTS(SELECT 1 FROM pragma_table_info('support_notifications') WHERE name='language')",[],|r|r.get(0))
}
fn notices(db: &Connection) -> rusqlite::Result<Vec<Notice>> {
    if !has_table(db, "support_notifications")? {
        return Ok(vec![]);
    }
    let language = if has_language(db)? {
        "language"
    } else {
        "'both'"
    };
    let mut statement=db.prepare(&format!("SELECT id,title,body,href,level,{language},is_active,created_at,updated_at FROM support_notifications ORDER BY id"))?;
    statement
        .query_map([], |r| {
            Ok(Notice {
                id: r.get(0)?,
                title: r.get(1)?,
                body: r.get(2)?,
                href: r.get(3)?,
                level: enum_level(&r.get::<_, String>(4)?).unwrap_or("info").into(),
                language: enum_language(&r.get::<_, String>(5)?)
                    .unwrap_or("both")
                    .into(),
                is_active: r.get::<_, i64>(6)? == 1,
                created_at: r.get(7)?,
                updated_at: r.get(8)?,
            })
        })?
        .collect()
}
fn goals(db: &Connection) -> rusqlite::Result<Vec<Goal>> {
    if !has_table(db, "support_fundraising_goals")? {
        return Ok(vec![]);
    }
    let mut statement=db.prepare("SELECT id,collected_rub,goal_rub,usd_rate,is_active,updated_at FROM support_fundraising_goals ORDER BY id")?;
    statement
        .query_map([], |r| {
            Ok(Goal {
                id: r.get(0)?,
                collected_rub: r.get(1)?,
                goal_rub: r.get(2)?,
                usd_rate: r.get(3)?,
                is_active: r.get::<_, i64>(4)? == 1,
                updated_at: r.get(5)?,
            })
        })?
        .collect()
}
fn known(db: &Connection, id: i64, notice: bool) -> Result<()> {
    let sql = if notice {
        "SELECT 1 FROM support_notifications WHERE id=?1"
    } else {
        "SELECT 1 FROM support_fundraising_goals WHERE id=?1"
    };
    let found = db.query_row(sql, [id], |r| r.get::<_, i64>(0)).optional()?;
    if found.is_none() {
        return Err(Failure::Invalid(if notice {
            "notification not found"
        } else {
            "goal not found"
        }));
    }
    Ok(())
}
fn apply(db: &Connection, action: Edit, now: i64) -> Result<Value> {
    let (notice, changed) = match action {
        Edit::NewNotice(patch) => {
            let count: i64 =
                db.query_row("SELECT COUNT(*) FROM support_notifications", [], |r| {
                    r.get(0)
                })?;
            if count >= 20 {
                return Err(Failure::Invalid("too many notifications"));
            }
            db.execute("INSERT INTO support_notifications(title,body,href,level,language,is_active,created_at,updated_at)
                VALUES(?1,?2,?3,?4,?5,1,?6,?6)",
                params![patch.title,patch.body,patch.href.flatten(),patch.level.unwrap_or("info"),patch.language.unwrap_or("ru"),now])?;
            (true, Some(db.last_insert_rowid()))
        }
        Edit::UpdateNotice(id, patch) => {
            known(db, id, true)?;
            let set_href = patch.href.is_some();
            db.execute("UPDATE support_notifications SET title=COALESCE(?2,title),body=COALESCE(?3,body),
                href=CASE WHEN ?4 THEN ?5 ELSE href END,level=COALESCE(?6,level),language=COALESCE(?7,language),updated_at=?8 WHERE id=?1",
                params![id,patch.title,patch.body,set_href,patch.href.flatten(),patch.level,patch.language,now])?;
            (true, Some(id))
        }
        Edit::ActiveNotice(id, active) => {
            known(db, id, true)?;
            db.execute(
                "UPDATE support_notifications SET is_active=?2,updated_at=?3 WHERE id=?1",
                params![id, active, now],
            )?;
            (true, None)
        }
        Edit::DeleteNotice(id) => {
            known(db, id, true)?;
            db.execute("DELETE FROM support_notifications WHERE id=?1", [id])?;
            (true, None)
        }
        Edit::NewGoal(patch) => {
            db.execute("INSERT INTO support_fundraising_goals(collected_rub,goal_rub,usd_rate,is_active,updated_at)
                VALUES(?1,?2,?3,NOT EXISTS(SELECT 1 FROM support_fundraising_goals),?4)",params![patch.collected,patch.goal,patch.rate.unwrap_or(1.0),now])?;
            (false, Some(db.last_insert_rowid()))
        }
        Edit::UpdateGoal(id, patch) => {
            known(db, id, false)?;
            db.execute("UPDATE support_fundraising_goals SET collected_rub=COALESCE(?2,collected_rub),goal_rub=COALESCE(?3,goal_rub),
                usd_rate=COALESCE(?4,usd_rate),updated_at=?5 WHERE id=?1",params![id,patch.collected,patch.goal,patch.rate,now])?;
            (false, Some(id))
        }
        Edit::ActiveGoal(id) => {
            known(db, id, false)?;
            db.execute(
                "UPDATE support_fundraising_goals SET is_active=0 WHERE is_active!=0",
                [],
            )?;
            db.execute(
                "UPDATE support_fundraising_goals SET is_active=1,updated_at=?2 WHERE id=?1",
                params![id, now],
            )?;
            (false, None)
        }
        Edit::DeleteGoal(id) => {
            known(db, id, false)?;
            db.execute("DELETE FROM support_fundraising_goals WHERE id=?1", [id])?;
            (false, None)
        }
    };
    let data = if notice {
        let list = notices(db)?;
        if let Some(id) = changed {
            json!({"ok":true,"notification":list.iter().find(|row| row.id==id),"notifications":list})
        } else {
            json!({"ok":true,"notifications":list})
        }
    } else {
        let list = goals(db)?;
        if let Some(id) = changed {
            json!({"ok":true,"goal":list.iter().find(|row| row.id==id),"goals":list})
        } else {
            json!({"ok":true,"goals":list})
        }
    };
    Ok(data)
}
fn read(state: &Support) -> rusqlite::Result<Value> {
    let mut db = match Connection::open_with_flags(
        &state.path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    ) {
        Ok(db) => db,
        Err(rusqlite::Error::SqliteFailure(code, _))
            if code.code == rusqlite::ErrorCode::CannotOpen =>
        {
            return Ok(json!({"notifications":[],"goals":[],"available":false}));
        }
        Err(error) => return Err(error),
    };
    db.busy_timeout(Duration::from_millis(250))?;
    let tx = db.transaction()?;
    let data = json!({"notifications":notices(&tx)?,"goals":goals(&tx)?,"available":true});
    tx.commit()?;
    Ok(data)
}
fn write(state: &Support, op: Edit, now: i64) -> Result<Value> {
    let mut db = Connection::open(&state.path)?;
    db.busy_timeout(Duration::from_millis(250))?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    // Initialize/migrate only content tables. Payment destination storage and
    // QR media are intentionally outside this operation.
    tx.execute_batch(SCHEMA)?;
    if !has_language(&tx)? {
        tx.execute_batch("ALTER TABLE support_notifications ADD COLUMN language TEXT NOT NULL DEFAULT 'both' CHECK(language IN ('ru','en','both'))")?;
    }
    let data = apply(&tx, op, now)?;
    tx.commit()?;
    Ok(data)
}
fn error(status: StatusCode, text: &str) -> Response {
    private(status, json!({"error":text}))
}
fn unavailable() -> Response {
    error(StatusCode::SERVICE_UNAVAILABLE, "Support content failed")
}
async fn route(State(state): State<Arc<Support>>, request: Request) -> Response {
    let now = crate::now_ms();
    let writing = request.method() == Method::POST;
    if let Err(status) = state.auth.require(request.headers(), now) {
        return error(
            status,
            if !writing {
                "admin_access_denied"
            } else if status == StatusCode::UNAUTHORIZED {
                "Unauthorized"
            } else {
                "Forbidden"
            },
        );
    }
    let operation = if writing {
        let json_content = request
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.split(';').next())
            .is_some_and(|v| v.trim().eq_ignore_ascii_case("application/json"));
        if !json_content {
            return error(
                StatusCode::UNSUPPORTED_MEDIA_TYPE,
                "Content-Type must be application/json",
            );
        }
        if !allowed_origin(request.headers(), state.origin.as_ref()) {
            return error(StatusCode::FORBIDDEN, "Invalid origin");
        }
        let parsed = tokio::time::timeout(
            Duration::from_secs(2),
            to_bytes(request.into_body(), 32 * 1024),
        )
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
            Err(Failure::Invalid(message)) => return error(StatusCode::BAD_REQUEST, message),
            Err(Failure::Storage(_)) => return unavailable(),
        }
    } else {
        None
    };
    let Ok(permit) = state.pending.clone().try_acquire_owned() else {
        return unavailable();
    };
    let outcome = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        match operation {
            Some(op) => write(&state, op, now),
            None => read(&state).map_err(Into::into),
        }
    })
    .await;
    match outcome {
        Ok(Ok(response)) => private(StatusCode::OK, response),
        Ok(Err(Failure::Invalid(message))) => error(StatusCode::BAD_REQUEST, message),
        Ok(Err(Failure::Storage(error))) => {
            eprintln!(
                "admin support content SQLite operation failed: {:?}",
                error.sqlite_error_code()
            );
            unavailable()
        }
        Err(_) => unavailable(),
    }
}
async fn options() -> Response {
    let mut res = StatusCode::NO_CONTENT.into_response();
    res.headers_mut().insert(
        "allow",
        HeaderValue::from_static("GET, HEAD, OPTIONS, POST"),
    );
    res
}
pub(crate) fn router() -> Router {
    let path = env::var_os("ADMIN_ANALYTICS_SQLITE_PATH")
        .filter(|p| !p.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/data/admin-analytics.db"));
    Router::new()
        .route(
            "/api/admin/support",
            get(route)
                .post(route)
                .options(options)
                .fallback(http::method_not_allowed),
        )
        .route("/api/admin/support/", any(http::trailing))
        .with_state(Arc::new(Support {
            auth: AdminAuth::new(),
            origin: configured_origin(),
            path,
            pending: Arc::new(Semaphore::new(4)),
        }))
}
