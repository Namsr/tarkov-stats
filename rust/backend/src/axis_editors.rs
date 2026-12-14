use crate::{
    admin_access::AdminAuth,
    auth_callback::valid_subject,
    axis_access::allowed_mutation_origin,
    http,
    showcase_admin::{configured_origin, private},
};
use axum::{
    Router,
    body::to_bytes,
    extract::{Request, State},
    http::{Method, StatusCode},
    response::Response,
    routing::{any, get},
};
use rusqlite::{Connection, OpenFlags, TransactionBehavior, params};
use serde::Serialize;
use serde_json::{Value, json};
use std::{
    env,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use tokio::sync::Semaphore;
use url::Origin;

const BODY_LIMIT: usize = 4096;
struct EditorState {
    path: PathBuf,
    auth: AdminAuth,
    origin: Option<Origin>,
    permits: Arc<Semaphore>,
}
#[derive(Serialize)]
struct Editor {
    subject: String,
    name: Option<String>,
    role: String,
}
struct Change {
    subject: String,
    role: Option<&'static str>,
}
fn invalid() -> Response {
    error(StatusCode::BAD_REQUEST, "invalid_editor")
}
fn unavailable() -> Response {
    error(StatusCode::SERVICE_UNAVAILABLE, "editors_unavailable")
}
fn error(status: StatusCode, text: &str) -> Response {
    private(status, json!({"error":text}))
}
fn parse(bytes: &[u8]) -> Option<Change> {
    let parsed: Value =
        serde_json::from_slice(bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes)).ok()?;
    let subject = parsed
        .get("subject")?
        .as_str()
        .filter(|s| valid_subject(s))?
        .to_owned();
    let enabled = parsed.get("enabled")?.as_bool()?;
    let role = match parsed.get("role") {
        None => Some("moderator"),
        Some(Value::Null) if !enabled => None,
        Some(Value::String(s)) => match s.as_str() {
            "moderator" => Some("moderator"),
            "player" => Some("player"),
            _ => return None,
        },
        _ => return None,
    };
    Some(Change {
        subject,
        role: enabled.then_some(role).flatten(),
    })
}
fn editors(db: &Connection) -> rusqlite::Result<Vec<Editor>> {
    db.prepare(
        "SELECT subject,name,role FROM (
      SELECT e.google_sub AS subject,a.name,'moderator' AS role FROM axis_kda_editors e
      LEFT JOIN axis_google_accounts a ON a.google_sub=e.google_sub
      UNION
      SELECT r.google_sub AS subject,a.name,r.role FROM axis_match_roles r
      LEFT JOIN axis_google_accounts a ON a.google_sub=r.google_sub
    ) ORDER BY subject",
    )?
    .query_map([], |r| {
        Ok(Editor {
            subject: r.get(0)?,
            name: r.get(1)?,
            role: r.get(2)?,
        })
    })?
    .collect()
}
fn apply(db: &Connection, change: Change) -> rusqlite::Result<()> {
    let sub = change.subject;
    if let Some(role) = change.role {
        db.execute(
            "INSERT INTO axis_match_roles(google_sub,role) VALUES(?1,?2)
           ON CONFLICT(google_sub) DO UPDATE SET role=excluded.role",
            params![sub, role],
        )?;
    } else {
        db.execute("DELETE FROM axis_match_roles WHERE google_sub=?1", [&sub])?;
    }
    if change.role == Some("moderator") {
        db.execute(
            "INSERT OR IGNORE INTO axis_kda_editors(google_sub) VALUES(?1)",
            [&sub],
        )?;
    } else {
        db.execute("DELETE FROM axis_kda_editors WHERE google_sub=?1", [&sub])?;
    }
    Ok(())
}
fn store(path: &Path, change: Option<Change>) -> rusqlite::Result<Value> {
    let write = change.is_some();
    let mode = if write {
        OpenFlags::SQLITE_OPEN_READ_WRITE
    } else {
        OpenFlags::SQLITE_OPEN_READ_ONLY
    };
    let mut db = Connection::open_with_flags(path, mode | OpenFlags::SQLITE_OPEN_NO_MUTEX)?;
    db.busy_timeout(Duration::from_millis(250))?;
    let behaviour = if write {
        TransactionBehavior::Immediate
    } else {
        TransactionBehavior::Deferred
    };
    let tx = db.transaction_with_behavior(behaviour)?;
    if let Some(change) = change {
        apply(&tx, change)?;
    }
    let current = editors(&tx)?;
    tx.commit()?;
    Ok(if write {
        json!({"ok":true,"editors":current})
    } else {
        json!({"editors":current})
    })
}
async fn route(State(state): State<Arc<EditorState>>, request: Request) -> Response {
    let write = request.method() == Method::POST;
    if let Err(status) = state.auth.require(request.headers(), crate::now_ms()) {
        return error(
            status,
            if !write {
                "admin_access_denied"
            } else if status == StatusCode::UNAUTHORIZED {
                "Unauthorized"
            } else {
                "Forbidden"
            },
        );
    }
    let change = if write {
        let json_type = request
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.split(';').next())
            .is_some_and(|v| v.trim().eq_ignore_ascii_case("application/json"));
        if !json_type {
            return error(
                StatusCode::UNSUPPORTED_MEDIA_TYPE,
                "Content-Type must be application/json",
            );
        }
        if !allowed_mutation_origin(request.headers(), state.origin.as_ref()) {
            return error(StatusCode::FORBIDDEN, "Invalid origin");
        }
        let Some(change) = tokio::time::timeout(
            Duration::from_secs(3),
            to_bytes(request.into_body(), BODY_LIMIT),
        )
        .await
        .ok()
        .and_then(Result::ok)
        .and_then(|body| parse(&body)) else {
            return invalid();
        };
        Some(change)
    } else {
        None
    };
    let Ok(permit) = state.permits.clone().try_acquire_owned() else {
        return unavailable();
    };
    match tokio::task::spawn_blocking(move || {
        let _permit = permit;
        store(&state.path, change).ok()
    })
    .await
    .ok()
    .flatten()
    {
        Some(body) => private(StatusCode::OK, body),
        None => unavailable(),
    }
}
pub(crate) fn router() -> Router {
    Router::new()
        .route(
            "/api/admin/axis-league/editors",
            get(route)
                .post(route)
                .options(crate::axis_access::options_read_write)
                .fallback(http::method_not_allowed),
        )
        .route("/api/admin/axis-league/editors/", any(http::trailing))
        .with_state(Arc::new(EditorState {
            path: env::var_os("ADMIN_ANALYTICS_SQLITE_PATH")
                .filter(|p| !p.is_empty())
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from("/data/admin-analytics.db")),
            auth: AdminAuth::new(),
            origin: configured_origin(),
            permits: Arc::new(Semaphore::new(4)),
        }))
}
