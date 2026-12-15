use crate::{
    arena::Limiter,
    auth_me::signed_claims,
    community_reports::{SCHEMA, aid, open},
    config, http,
};
use axum::{
    Json, Router,
    body::to_bytes,
    extract::{Request, State},
    http::{HeaderMap, HeaderValue, StatusCode},
    response::{IntoResponse, Response},
    routing::{any, post},
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use percent_encoding::percent_decode_str;
use ring::{
    hmac,
    rand::{SecureRandom, SystemRandom},
};
use rusqlite::{Connection, TransactionBehavior, params};
use serde::Serialize;
use serde_json::{Value, json};
use std::{
    env,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::Semaphore;

const COOKIE: &str = "seasonal_helper";
const MONTH: i64 = 30 * 24 * 60 * 60;
const CANDIDATES: &str = "SELECT r.aid,COUNT(*) AS report_count,MAX(r.created_at) AS last_reported_at,
 (SELECT mode FROM suspect_reports WHERE aid=r.aid ORDER BY created_at DESC,user_sub DESC LIMIT 1),
 (SELECT cycle_id FROM suspect_reports WHERE aid=r.aid ORDER BY created_at DESC,user_sub DESC LIMIT 1)
 FROM suspect_reports r WHERE NOT EXISTS(
 SELECT 1 FROM ban_review_votes WHERE helper_id=?1 AND aid=r.aid)
 GROUP BY r.aid ORDER BY report_count DESC,last_reported_at DESC,r.aid ASC LIMIT ?2";

struct Reviews {
    path: PathBuf,
    key: Option<hmac::Key>,
    secure: bool,
    trusted: String,
    claim: Mutex<Limiter>,
    vote: Mutex<Limiter>,
    pending: Arc<Semaphore>,
}
#[derive(Clone, Copy)]
enum Route {
    Claim,
    Vote,
}
enum Work {
    Claim(i64),
    Vote(i64, &'static str),
}
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Candidate {
    aid: i64,
    report_count: i64,
    last_reported_at: i64,
    mode: String,
    cycle_id: String,
}
fn subject(value: &str) -> bool {
    value.len() == 36 && value.bytes().all(|c| c.is_ascii_hexdigit() || c == b'-')
}
pub(crate) fn cookie(headers: &HeaderMap) -> Option<Result<String, ()>> {
    headers
        .get_all("cookie")
        .iter()
        .filter_map(|line| line.to_str().ok())
        .flat_map(|line| line.split(';'))
        .filter_map(|part| {
            let (name, value) = part.trim_start().split_once('=')?;
            (name == COOKIE).then_some(value)
        })
        .next_back()
        .filter(|value| !value.is_empty())
        .map(|value| {
            percent_decode_str(value)
                .decode_utf8()
                .map(|value| value.into_owned())
                .map_err(|_| ())
        })
}
pub(crate) fn enabled() -> bool {
    signing_key().is_some()
}
fn signing_key() -> Option<hmac::Key> {
    if env::var("COMMUNITY_REVIEW_ENABLED").as_deref() != Ok("true") {
        return None;
    }
    secret_key()
}
pub(crate) fn secret_key() -> Option<hmac::Key> {
    let raw = env::var("HELPER_COOKIE_SECRET").ok()?;
    let secret = config::trim(&raw);
    (secret.encode_utf16().count() >= 32)
        .then(|| hmac::Key::new(hmac::HMAC_SHA256, secret.as_bytes()))
}
pub(crate) fn mint(key: &hmac::Key, now: i64) -> Option<(String, String)> {
    let mut bytes = [0u8; 16];
    SystemRandom::new().fill(&mut bytes).ok()?;
    bytes[6] = 0x40 | (bytes[6] & 15);
    bytes[8] = 0x80 | (bytes[8] & 63);
    let mut sub = String::with_capacity(36);
    use std::fmt::Write as _;
    for (i, b) in bytes.iter().enumerate() {
        if matches!(i, 4 | 6 | 8 | 10) {
            sub.push('-');
        }
        write!(&mut sub, "{b:02x}").ok()?;
    }
    let header = URL_SAFE_NO_PAD.encode(br#"{"alg":"HS256"}"#);
    let payload = URL_SAFE_NO_PAD.encode(
        json!({
            "scope":"seasonal-helper", "sub":sub, "iat":now, "exp":now+MONTH,
        })
        .to_string(),
    );
    let prefix = format!("{header}.{payload}");
    let tag = hmac::sign(key, prefix.as_bytes());
    Some((
        sub,
        format!("{prefix}.{}", URL_SAFE_NO_PAD.encode(tag.as_ref())),
    ))
}
pub(crate) fn verify(key: &hmac::Key, token: &str, now: i64) -> Option<String> {
    let claims = signed_claims(key, token, now)?;
    if claims["scope"] != "seasonal-helper" {
        return None;
    }
    let sub = claims["sub"].as_str()?;
    subject(sub).then(|| sub.to_owned())
}
pub(crate) fn set_cookie_header(token: &str, secure: bool) -> HeaderValue {
    let secure = if secure { "; Secure" } else { "" };
    HeaderValue::from_str(&format!(
        "{COOKIE}={token}; Path=/; Max-Age={MONTH}; HttpOnly; SameSite=Lax{secure}"
    ))
    .expect("generated cookie")
}
fn error(status: StatusCode, message: &'static str) -> Response {
    send(status, json!({"error":message}), None)
}
fn unavailable() -> Response {
    error(StatusCode::SERVICE_UNAVAILABLE, "Storage unavailable")
}
fn send(status: StatusCode, data: Value, cookie: Option<HeaderValue>) -> Response {
    let mut result = (status, Json(data)).into_response();
    result
        .headers_mut()
        .insert("cache-control", HeaderValue::from_static("no-store"));
    if let Some(value) = cookie {
        result.headers_mut().insert("set-cookie", value);
    }
    result
}
async fn parse(r: Request, kind: Route) -> Option<Work> {
    let bytes = tokio::time::timeout(Duration::from_secs(2), to_bytes(r.into_body(), 8192))
        .await
        .ok()?
        .ok()?;
    let body: Value =
        serde_json::from_slice(bytes.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(&bytes)).ok()?;
    let obj = body.as_object()?;
    match kind {
        Route::Claim if obj.len() == 1 => {
            let n = obj.get("limit")?.as_f64()?;
            (n.fract() == 0.0 && (1.0..=3.0).contains(&n)).then_some(Work::Claim(n as i64))
        }
        Route::Vote if obj.len() == 2 => {
            let aid = aid(obj.get("aid")?)?;
            let verdict = match obj.get("verdict")?.as_str()? {
                "yes" => "yes",
                "no" => "no",
                _ => return None,
            };
            Some(Work::Vote(aid, verdict))
        }
        _ => None,
    }
}
fn candidates(db: &Connection, sub: &str, limit: i64) -> rusqlite::Result<Vec<Candidate>> {
    let mut stmt = db.prepare(CANDIDATES)?;
    stmt.query_map(params![sub, limit], |r| {
        Ok(Candidate {
            aid: r.get(0)?,
            report_count: r.get(1)?,
            last_reported_at: r.get(2)?,
            mode: r.get(3)?,
            cycle_id: r.get(4)?,
        })
    })?
    .collect()
}
fn uninitialized(path: &std::path::Path, error: &rusqlite::Error) -> bool {
    matches!(error, rusqlite::Error::SqliteFailure(code, _) if code.code == rusqlite::ErrorCode::CannotOpen)
        && !path.try_exists().unwrap_or(true)
        && path.parent().is_some_and(|parent| parent.is_dir())
}

fn query(state: &Reviews, work: Work, sub: &str, now: i64) -> rusqlite::Result<Option<Value>> {
    match work {
        Work::Claim(limit) => {
            // A brand-new installation has no reports. Claim is read only:
            // a real report is the only user action that needs to create it.
            let db = match open(&state.path, false, false) {
                Ok(db) => db,
                Err(ref error) if uninitialized(&state.path, error) => {
                    return Ok(Some(json!({"candidates":[]})));
                }
                Err(e) => return Err(e),
            };
            Ok(Some(json!({"candidates":candidates(&db,sub,limit)?})))
        }
        Work::Vote(aid, verdict) => {
            let mut db = match open(&state.path, true, false) {
                Ok(db) => db,
                Err(ref error) if uninitialized(&state.path, error) => return Ok(None),
                Err(error) => return Err(error),
            };
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            // This does not touch moderation tables or perform a ban.
            let exists: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM suspect_reports WHERE aid=?1)",
                [aid],
                |row| row.get(0),
            )?;
            if !exists {
                return Ok(None);
            }
            tx.execute_batch(SCHEMA)?;
            let changed = tx.execute(
                "INSERT OR IGNORE INTO ban_review_votes (helper_id,aid,verdict,created_at)
                VALUES (?1,?2,?3,?4)",
                params![sub, aid, verdict, now],
            )?;
            let after = candidates(&tx, sub, 3)?;
            tx.commit()?;
            Ok(Some(json!({"already":changed==0,"candidates":after})))
        }
    }
}
async fn handle(State(state): State<Arc<Reviews>>, request: Request, kind: Route) -> Response {
    let now = crate::now_ms();
    let ip = request
        .headers()
        .get(&state.trusted)
        .and_then(|v| v.to_str().ok())
        .map(config::trim)
        .filter(|v| !v.is_empty() && v.len() <= 128)
        .unwrap_or("unknown");
    let (limiter, maximum) = match kind {
        Route::Claim => (&state.claim, 10),
        Route::Vote => (&state.vote, 20),
    };
    if !limiter.lock().unwrap().allow_max(ip, now, maximum) {
        return error(StatusCode::TOO_MANY_REQUESTS, "Rate limit exceeded");
    }
    let Some(key) = state.key.as_ref() else {
        return error(StatusCode::NOT_FOUND, "Feature unavailable");
    };
    let token = cookie(request.headers());
    let invalid = || error(StatusCode::UNAUTHORIZED, "Invalid helper session");
    let do_verify =
        |token: Result<String, ()>| token.ok().and_then(|token| verify(key, &token, now / 1000));
    let (sub, work) = match kind {
        Route::Claim => {
            let Some(work) = parse(request, kind).await else {
                return error(StatusCode::BAD_REQUEST, "Invalid body");
            };
            let sub = match token {
                Some(raw) => match do_verify(raw) {
                    Some(sub) => Some(sub),
                    None => return invalid(),
                },
                None => None,
            };
            (sub, work)
        }
        Route::Vote => {
            let Some(sub) = token.and_then(do_verify) else {
                return invalid();
            };
            let Some(work) = parse(request, kind).await else {
                return error(StatusCode::BAD_REQUEST, "Invalid body");
            };
            (Some(sub), work)
        }
    };
    let (sub, set_cookie) = if let Some(sub) = sub {
        (sub, None)
    } else {
        let Some((sub, token)) = mint(key, now / 1000) else {
            return error(
                StatusCode::SERVICE_UNAVAILABLE,
                "Helper session unavailable",
            );
        };
        let value = set_cookie_header(&token, state.secure);
        (sub, Some(value))
    };
    let Ok(permit) = state.pending.clone().try_acquire_owned() else {
        return unavailable();
    };
    let task = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        query(&state, work, &sub, now)
    });
    let outcome = tokio::time::timeout(Duration::from_secs(3), task)
        .await
        .ok()
        .and_then(Result::ok);
    match outcome {
        Some(Ok(Some(value))) => send(StatusCode::OK, value, set_cookie),
        Some(Ok(None)) => error(StatusCode::NOT_FOUND, "Candidate not found"),
        _ => unavailable(),
    }
}
async fn claim(state: State<Arc<Reviews>>, request: Request) -> Response {
    handle(state, request, Route::Claim).await
}
async fn vote(state: State<Arc<Reviews>>, request: Request) -> Response {
    handle(state, request, Route::Vote).await
}
async fn options() -> Response {
    let mut result = StatusCode::NO_CONTENT.into_response();
    result
        .headers_mut()
        .insert("allow", HeaderValue::from_static("OPTIONS, POST"));
    result
}
pub(crate) fn router() -> Router {
    let state = Arc::new(Reviews {
        path: env::var_os("REPORTS_SQLITE_PATH")
            .filter(|p| !p.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("/data/community-reports.db")),
        key: signing_key(),
        secure: env::var("NODE_ENV").as_deref() == Ok("production"),
        trusted: config::trusted_ip_header(env::var("TRUSTED_IP_HEADER").ok().as_deref()),
        claim: Mutex::default(),
        vote: Mutex::default(),
        pending: Arc::new(Semaphore::new(8)),
    });
    Router::new()
        .route(
            "/api/community/ban-reviews/claim",
            post(claim)
                .options(options)
                .fallback(http::method_not_allowed),
        )
        .route(
            "/api/community/ban-reviews/vote",
            post(vote)
                .options(options)
                .fallback(http::method_not_allowed),
        )
        .route("/api/community/ban-reviews/claim/", any(http::trailing))
        .route("/api/community/ban-reviews/vote/", any(http::trailing))
        .with_state(state)
}
