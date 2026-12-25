//! Admin annotations and explicitly enabled manual ban moderation.

mod bans;

use crate::{
    admin_access::AdminAuth,
    arena, config, http, now_ms,
    showcase_admin::{allowed_origin, configured_origin, private},
};
use axum::{
    Router,
    body::to_bytes,
    extract::{Request, State},
    http::{HeaderValue, StatusCode},
    response::{IntoResponse, Response},
    routing::{any, patch, post},
};
use rusqlite::{Connection, OpenFlags, OptionalExtension, Row, TransactionBehavior, params};
use serde_json::{Value, json};
use std::{
    env,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use tokio::sync::Semaphore;
use url::Origin;

const PATH: &str = "/api/admin/reviews";
const SCHEMA: &str = "CREATE TABLE IF NOT EXISTS admin_reviews (
    aid INTEGER PRIMARY KEY,
    status TEXT NOT NULL CHECK (status IN ('reviewed','false_positive','confirmed')),
    note TEXT, updated_at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS admin_audit_log (
    id INTEGER PRIMARY KEY AUTOINCREMENT, aid INTEGER NOT NULL,
    action TEXT NOT NULL CHECK (action IN ('review','ban','restore')),
    previous_status TEXT, next_status TEXT, detail TEXT, created_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_admin_audit_aid_time ON admin_audit_log(aid,created_at DESC)";
struct App {
    auth: AdminAuth,
    origin: Option<Origin>,
    db: PathBuf,
    bans: PathBuf,
    players: PathBuf,
    progression: PathBuf,
    reports: PathBuf,
    gate: Arc<Semaphore>,
}
struct Edit {
    aid: i64,
    status: &'static str,
    note: Option<String>,
}
fn parse(body: &Value) -> Result<Edit, &'static str> {
    let bad = "Invalid review";
    let aid = body["aid"]
        .as_f64()
        .or_else(|| body["aid"].as_str().and_then(arena::number))
        .filter(|value| (1. ..=9_007_199_254_740_991.).contains(value) && value.fract() == 0.)
        .ok_or(bad)? as i64;
    let status = match body["status"].as_str() {
        Some("reviewed") => "reviewed",
        Some("false_positive") => "false_positive",
        _ => return Err(bad),
    };
    let note = if body["note"].is_null() {
        None
    } else {
        let text = config::trim(body["note"].as_str().ok_or(bad)?);
        if text.encode_utf16().count() > 2000 {
            return Err("text is too long");
        }
        (!text.is_empty()).then(|| text.into())
    };
    Ok(Edit { aid, status, note })
}

fn optional_db(path: &Path) -> rusqlite::Result<Option<Connection>> {
    match Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    ) {
        Ok(db) => {
            db.busy_timeout(Duration::from_millis(250))?;
            Ok(Some(db))
        }
        Err(rusqlite::Error::SqliteFailure(code, _))
            if code.code == rusqlite::ErrorCode::CannotOpen
                && matches!(path.try_exists(), Ok(false)) =>
        {
            Ok(None)
        }
        Err(error) => Err(error),
    }
}
fn table(db: &Connection, name: &str) -> rusqlite::Result<bool> {
    db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name=?1 AND type='table')",
        [name],
        |row| row.get(0),
    )
}
fn risk(db: &Connection, aid: i64) -> rusqlite::Result<Option<Value>> {
    if !table(db, "risk_evaluations")? {
        return Ok(None);
    }
    db.query_row("SELECT * FROM risk_evaluations WHERE aid=?1 AND mode<>'arena'
      ORDER BY score DESC,evaluated_at DESC,mode,cycle_id LIMIT 1",[aid],|r|{
        let factors=r.get_ref("factors_json").ok().and_then(|v|v.as_str().ok())
            .filter(|raw|raw.len()<=1024*1024)
            .and_then(|raw|serde_json::from_str::<Vec<Value>>(raw).ok()).unwrap_or_default();
        let optional_int=|key|r.get::<_,Option<i64>>(key).unwrap_or(None);
        let availability=r.get::<_,Option<String>>("availability").unwrap_or(None)
            .filter(|item|matches!(item.as_str(),"available"|"partial"|"unavailable"));
        Ok(json!({"aid":aid,"mode":r.get::<_,String>("mode")?,"cycleId":r.get::<_,String>("cycle_id")?,
            "score":r.get::<_,i64>("score")?,"tier":r.get::<_,String>("tier")?,"factors":factors,
            "scoreVersion":r.get::<_,i64>("score_version")?,"profileUpdatedAt":r.get::<_,i64>("profile_updated_at")?,
            "evaluatedAt":r.get::<_,i64>("evaluated_at")?,"sampleN":optional_int("sample_n"),
            "confidence":r.get::<_,Option<f64>>("confidence").unwrap_or(None),
            "freshnessAt":optional_int("freshness_at"),"availability":availability,
            "profileParserVersion":optional_int("profile_parser_version")}))
    }).optional()
}
fn query_sources(
    db: &Connection,
    sql: &str,
    aid: i64,
    sources: &mut Vec<String>,
) -> rusqlite::Result<()> {
    let mut statement = db.prepare(sql)?;
    let source = |row: &Row<'_>| row.get::<_, Option<String>>(0);
    for row in statement.query_map([aid], source)? {
        let value = row?.unwrap_or_else(|| "legacy_unknown".into());
        if !sources.contains(&value) {
            sources.push(value);
        }
    }
    Ok(())
}
fn ban_provenance(app: &App, aid: i64) -> rusqlite::Result<(Option<String>, bool, bool)> {
    let mut sources = Vec::new();
    if let Some(mut bans) = optional_db(&app.bans)? {
        let tx = bans.transaction()?;
        if table(&tx, "banned_accounts")? {
            query_sources(
                &tx,
                "SELECT source FROM banned_accounts WHERE aid=?1",
                aid,
                &mut sources,
            )?;
        }
        if table(&tx, "ban_confirmations")? {
            query_sources(
                &tx,
                "SELECT source FROM ban_confirmations WHERE aid=?1 GROUP BY source ORDER BY MIN(rowid)",
                aid,
                &mut sources,
            )?;
        }
        tx.commit()?;
    }
    if let Some(progression) = optional_db(&app.progression)?
        && table(&progression, "upstream_ban_confirmations")?
    {
        query_sources(
            &progression,
            "SELECT source FROM upstream_ban_confirmations WHERE aid=?1",
            aid,
            &mut sources,
        )?;
    }
    let confirmed = !sources.is_empty();
    let can_restore = confirmed && sources.iter().all(|source| source == "admin_manual");
    Ok((sources.into_iter().next(), confirmed, can_restore))
}
fn reports(app: &App, aid: i64) -> rusqlite::Result<i64> {
    if let Some(db) = optional_db(&app.reports)?
        && table(&db, "suspect_reports")?
    {
        return db.query_row(
            "SELECT COUNT(*) FROM suspect_reports WHERE aid=?1",
            [aid],
            |row| row.get(0),
        );
    }
    Ok(0)
}
fn write(app: &App, edit: Edit) -> rusqlite::Result<Value> {
    // Supporting databases are read-only and optional when not provisioned.
    // Read before taking the writer lock so a bad dependency cannot consume
    // an audit action that this handler then reports as failed.
    let (ban_source, banned, can_restore) = ban_provenance(app, edit.aid)?;
    let community_reports = reports(app, edit.aid)?;
    let mut db = Connection::open(&app.db)?;
    db.busy_timeout(Duration::from_millis(250))?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    tx.execute_batch(SCHEMA)?;
    let risk = risk(&tx, edit.aid)?;
    let automatic = risk
        .as_ref()
        .and_then(|r| r["score"].as_i64())
        .is_some_and(|score| score >= 20);
    let at = now_ms();
    let prior = tx
        .query_row(
            "SELECT status FROM admin_reviews WHERE aid=?1",
            [edit.aid],
            |row| row.get::<_, String>(0),
        )
        .optional()?
        .unwrap_or_else(|| "new".into());
    tx.execute("INSERT INTO admin_reviews(aid,status,note,updated_at) VALUES(?1,?2,?3,?4)
      ON CONFLICT(aid) DO UPDATE SET status=excluded.status,note=excluded.note,updated_at=excluded.updated_at",
      params![edit.aid,edit.status,edit.note,at])?;
    tx.execute(
        "INSERT INTO admin_audit_log(aid,action,previous_status,next_status,detail,created_at)
      VALUES(?1,'review',?2,?3,NULL,?4)",
        params![edit.aid, prior, edit.status, at],
    )?;
    tx.commit()?;
    Ok(json!({"ok":true,"moderation":{"aid":edit.aid,"risk":risk,
      "review":{"status":edit.status,"note":edit.note,"updatedAt":at},
      "sources":{"automaticRisk":automatic,"communityReports":community_reports,"confirmedBan":banned},
      "banSource":ban_source,"canRestoreManualBan":can_restore}}))
}
fn error(status: StatusCode, text: &'static str) -> Response {
    private(status, json!({"error":text}))
}
fn unavailable() -> Response {
    error(StatusCode::SERVICE_UNAVAILABLE, "Review failed")
}
async fn authorized_json(app: &App, req: Request) -> Result<Option<Value>, Box<Response>> {
    if let Err(status) = app.auth.require(req.headers(), now_ms()) {
        return Err(Box::new(error(
            status,
            if status == StatusCode::UNAUTHORIZED {
                "Unauthorized"
            } else {
                "Forbidden"
            },
        )));
    }
    let json_type = req
        .headers()
        .get("content-type")
        .and_then(|value| value.to_str().ok())
        .and_then(|s| s.split(';').next())
        .is_some_and(|s| s.trim().eq_ignore_ascii_case("application/json"));
    if !json_type {
        return Err(Box::new(error(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "Content-Type must be application/json",
        )));
    }
    if !allowed_origin(req.headers(), app.origin.as_ref()) {
        return Err(Box::new(error(StatusCode::FORBIDDEN, "Invalid origin")));
    }
    Ok(
        tokio::time::timeout(Duration::from_secs(2), to_bytes(req.into_body(), 32 * 1024))
            .await
            .ok()
            .and_then(std::result::Result::ok)
            .and_then(|bytes| {
                serde_json::from_slice::<Value>(
                    bytes.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(&bytes),
                )
                .ok()
            }),
    )
}
async fn respond(State(app): State<Arc<App>>, req: Request) -> Response {
    let body = match authorized_json(&app, req).await {
        Ok(value) => value,
        Err(response) => return *response,
    };
    let edit = match body.as_ref().ok_or("Invalid review").and_then(parse) {
        Ok(edit) => edit,
        Err(message) => return error(StatusCode::BAD_REQUEST, message),
    };
    let Ok(permit) = app.gate.clone().try_acquire_owned() else {
        return unavailable();
    };
    match tokio::task::spawn_blocking(move || {
        let _permit = permit;
        write(&app, edit)
    })
    .await
    {
        Ok(Ok(response)) => private(StatusCode::OK, response),
        _ => unavailable(),
    }
}
async fn options() -> Response {
    let mut res = StatusCode::NO_CONTENT.into_response();
    res.headers_mut()
        .insert("allow", HeaderValue::from_static("OPTIONS, PATCH"));
    res
}
pub(crate) fn router() -> Router {
    let state = Arc::new(App {
        auth: AdminAuth::new(),
        origin: configured_origin(),
        db: configured_path(&["ADMIN_ANALYTICS_SQLITE_PATH"], "/data/admin-analytics.db"),
        bans: configured_path(&["BANS_SQLITE_PATH", "BANS_DB_PATH"], "/data/bans.db"),
        players: configured_path(&["SQLITE_PATH"], "/data/players.db"),
        progression: configured_path(
            &["PROGRESSION_SQLITE_PATH", "PROGRESSION_DB_PATH"],
            "/data/progression.db",
        ),
        reports: configured_path(&["REPORTS_SQLITE_PATH"], "/data/community-reports.db"),
        gate: Arc::new(Semaphore::new(4)),
    });
    let mut routes = Router::new()
        .route(
            PATH,
            patch(respond)
                .options(options)
                .fallback(http::method_not_allowed),
        )
        .route("/api/admin/reviews/", any(http::trailing));
    if env::var("RUST_ADMIN_BANS_API_ENABLED").as_deref() == Ok("true") {
        bans::schedule_repair(&state);
        routes = routes
            .route(
                "/api/admin/bans",
                post(bans::confirm)
                    .options(crate::http::options_post)
                    .fallback(http::method_not_allowed),
            )
            .route("/api/admin/bans/", any(http::trailing))
            .route(
                "/api/admin/bans/restore",
                post(bans::restore)
                    .options(crate::http::options_post)
                    .fallback(http::method_not_allowed),
            )
            .route("/api/admin/bans/restore/", any(http::trailing));
    }
    routes.with_state(state)
}

fn moderation(app: &App, db: &Connection, aid: i64) -> rusqlite::Result<Value> {
    let risk = risk(db, aid)?;
    let automatic = risk
        .as_ref()
        .and_then(|r| r["score"].as_i64())
        .is_some_and(|score| score >= 20);
    let reports = reports(app, aid)?;
    let (ban_source, banned, can_restore) = ban_provenance(app, aid)?;
    let review=db.query_row("SELECT status,note,updated_at FROM admin_reviews WHERE aid=?1",[aid],|r|{
        Ok(json!({"status":r.get::<_,String>(0)?,"note":r.get::<_,Option<String>>(1)?,"updatedAt":r.get::<_,i64>(2)?}))
    }).optional()?.unwrap_or_else(||json!({"status":"new","note":null,"updatedAt":null}));
    Ok(
        json!({"aid":aid,"risk":risk,"review":review,"sources":{"automaticRisk":automatic,
        "communityReports":reports,"confirmedBan":banned},"banSource":ban_source,"canRestoreManualBan":can_restore}),
    )
}

fn configured_path(names: &[&str], default: &str) -> PathBuf {
    names
        .iter()
        .find_map(|name| env::var_os(name).filter(|path| !path.is_empty()))
        .map_or_else(|| PathBuf::from(default), PathBuf::from)
}
