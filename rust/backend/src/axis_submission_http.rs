use crate::{
    auth_callback::{User, cookie, signing_key},
    auth_me::verify,
    axis_access::{allowed_mutation_origin, can_submit},
    axis_ocr_context::{self, UploadRoster},
    axis_ocr_onnx::Recognizer,
    axis_ocr_photo::PhotoError,
    axis_ocr_upload,
    axis_submission_write::{self, Outcome},
    config::trim,
    http,
    showcase_admin::{configured_origin, private},
};
use axum::{
    Router,
    body::Bytes,
    body::to_bytes,
    extract::{Request, State},
    http::HeaderMap,
    http::StatusCode,
    response::Response,
    routing::{any, post},
};
use ring::hmac;
use rusqlite::{Connection, OpenFlags};
use serde_json::{Value, json};
use std::{
    env,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::Semaphore;
use url::Origin;

mod discord;
mod moderation;

const BODY_LIMIT: usize = (10_usize * 1024 * 1024).div_ceil(3) * 4 + 1024;
type Reply = (StatusCode, Value);
struct Environment {
    vips: PathBuf,
    onnx: PathBuf,
    assets: PathBuf,
}
struct Submit {
    key: Option<hmac::Key>,
    admin: Option<String>,
    archive: PathBuf,
    players: PathBuf,
    origin: Option<Origin>,
    env: Option<Environment>,
    model: Mutex<Option<Recognizer>>,
    pending: Arc<Semaphore>,
}
fn deny(status: StatusCode, id: &str) -> Reply {
    (status, json!({"error":id}))
}
fn unavailable() -> Reply {
    deny(StatusCode::SERVICE_UNAVAILABLE, "ocr_unavailable")
}
fn invalid() -> Reply {
    deny(StatusCode::BAD_REQUEST, "invalid_submission")
}
fn mismatch() -> Reply {
    deny(
        StatusCode::UNPROCESSABLE_ENTITY,
        "screenshot_match_mismatch",
    )
}
fn response((status, body): Reply) -> Response {
    private(status, body)
}
fn user(state: &Submit, token: &str) -> Option<User> {
    verify(state.key.as_ref()?, token, crate::now_ms() / 1000)
}
fn allowed(path: &std::path::Path, sub: &str) -> bool {
    Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .ok()
    .is_some_and(|db| can_submit(&db, sub))
}
fn parse(raw: &[u8]) -> Option<(i64, String)> {
    let raw: Value =
        serde_json::from_slice(raw.strip_prefix(b"\xef\xbb\xbf").unwrap_or(raw)).ok()?;
    let number = raw
        .get("matchNumber")?
        .as_f64()
        .filter(|n| n.fract() == 0. && (1.0..=9_007_199_254_740_991.0).contains(n))?;
    let photo = raw.get("photo")?;
    let image = photo
        .get("data")?
        .as_str()
        .filter(|bytes| !bytes.is_empty())?;
    if let Some(expected) = photo.get("expected")
        && !expected.is_null()
        && !expected.as_str().is_some_and(|s| {
            s.len() == 64
                && s.bytes()
                    .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
        })
    {
        return None;
    }
    Some((number as i64, image.into()))
}
fn recognize(
    state: &Submit,
    input: &str,
) -> Result<
    (
        crate::axis_ocr_photo::Photo,
        crate::axis_ocr_onnx::Recognized,
    ),
    Reply,
> {
    let env = state.env.as_ref().ok_or_else(unavailable)?;
    let mut model = state.model.lock().map_err(|_| unavailable())?;
    if model.is_none() {
        let engine = Recognizer::new(&env.onnx, &env.assets).map_err(|_| unavailable())?;
        *model = Some(engine);
    }
    let engine = model.as_mut().ok_or_else(unavailable)?;
    axis_ocr_upload::upload(&env.vips, engine, input).map_err(|error| {
        match error.downcast_ref::<PhotoError>() {
            Some(PhotoError::TooLarge) => deny(StatusCode::PAYLOAD_TOO_LARGE, "photo_too_large"),
            Some(PhotoError::Invalid) => invalid(),
            Some(PhotoError::Unavailable) => unavailable(),
            None if error.to_string() == "could not detect the Axis scoreboard" => mismatch(),
            None => unavailable(),
        }
    })
}
fn is_json(headers: &HeaderMap) -> bool {
    headers
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split(';').next())
        .is_some_and(|v| v.trim().eq_ignore_ascii_case("application/json"))
}
async fn read_bounded(request: Request) -> Result<Bytes, Reply> {
    if request
        .headers()
        .get("content-length")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<usize>().ok())
        .is_some_and(|n| n > BODY_LIMIT)
    {
        return Err(deny(StatusCode::PAYLOAD_TOO_LARGE, "photo_too_large"));
    }
    let raw = tokio::time::timeout(
        Duration::from_secs(8),
        to_bytes(request.into_body(), BODY_LIMIT),
    )
    .await;
    match raw {
        Ok(Ok(bytes)) => Ok(bytes),
        Ok(Err(err))
            if std::error::Error::source(&err)
                .is_some_and(|e| e.is::<http_body_util::LengthLimitError>()) =>
        {
            Err(deny(StatusCode::PAYLOAD_TOO_LARGE, "photo_too_large"))
        }
        _ => Err(unavailable()),
    }
}

fn process(state: &Submit, auth: &str, number: i64, input: &str) -> Reply {
    if state.env.is_none() {
        return unavailable();
    }
    let roster = match axis_ocr_context::for_upload(&state.archive, &state.players, number) {
        Ok(UploadRoster::Found(people)) => people,
        Ok(UploadRoster::Missing) => return deny(StatusCode::NOT_FOUND, "match_not_found"),
        Ok(UploadRoster::Unsupported) => return mismatch(),
        Err(_) => return unavailable(),
    };
    let (photo, result) = match recognize(state, input) {
        Ok(v) => v,
        Err(reply) => return reply,
    };
    let Some(actor) = user(state, auth) else {
        return deny(StatusCode::UNAUTHORIZED, "Unauthorized");
    };
    let name = trim(&actor.name);
    let name = (!name.is_empty() && name != actor.email && name.encode_utf16().count() <= 200)
        .then(|| name.to_owned());
    let Ok(value) = serde_json::to_value(result) else {
        return unavailable();
    };
    let Ok(work) =
        axis_submission_write::from_server(number, photo, &roster, &value, actor.sub.clone(), name)
    else {
        return mismatch();
    };
    let admin = state.admin.as_deref() == Some(actor.sub.as_str());
    match axis_submission_write::submit(&state.archive, work, crate::now_ms(), admin, false) {
        Ok(Outcome::Saved(out)) => (
            StatusCode::OK,
            json!({"ok":true,"matchNumber":number,
            "players":out["players"],"rounds":out["rounds"],"photo":out["photo"]}),
        ),
        Ok(Outcome::Forbidden) => deny(StatusCode::FORBIDDEN, "Forbidden"),
        Ok(Outcome::Stale) => deny(StatusCode::CONFLICT, "submission_conflict"),
        Ok(Outcome::Missing) => deny(StatusCode::NOT_FOUND, "match_not_found"),
        _ => unavailable(),
    }
}
async fn route(State(state): State<Arc<Submit>>, request: Request) -> Response {
    let Some((token, actor)) = cookie(request.headers(), "session")
        .and_then(|token| user(&state, &token).map(|actor| (token, actor)))
    else {
        return response(deny(StatusCode::UNAUTHORIZED, "Unauthorized"));
    };
    let Ok(permit) = state.pending.clone().try_acquire_owned() else {
        return response(unavailable());
    };
    if state.admin.as_deref() != Some(&actor.sub) {
        let path = state.archive.clone();
        let authorized = tokio::task::spawn_blocking(move || allowed(&path, &actor.sub))
            .await
            .unwrap_or(false);
        if !authorized {
            return response(deny(StatusCode::FORBIDDEN, "Forbidden"));
        }
    }
    if !is_json(request.headers()) {
        return response(deny(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "Content-Type must be application/json",
        ));
    }
    if !allowed_mutation_origin(request.headers(), state.origin.as_ref()) {
        return response(deny(StatusCode::FORBIDDEN, "Invalid origin"));
    }
    let bytes = match read_bounded(request).await {
        Ok(bytes) => bytes,
        Err(reply) => return response(reply),
    };
    let Some((number, input)) = parse(&bytes) else {
        return response(invalid());
    };
    drop(bytes);
    let done = tokio::task::spawn_blocking(move || {
        let _admission = permit;
        process(&state, &token, number, &input)
    })
    .await;
    response(done.unwrap_or_else(|_| unavailable()))
}
pub(crate) fn router() -> Router {
    let browser = env::var("RUST_AXIS_SUBMISSION_API_ENABLED").as_deref() == Ok("true");
    let discord = env::var("RUST_AXIS_DISCORD_SUBMISSION_API_ENABLED").as_deref() == Ok("true");
    let moderator = env::var("RUST_AXIS_MATCH_STATS_API_ENABLED").as_deref() == Ok("true");
    if !browser && !discord && !moderator {
        return Router::new();
    }
    let path = |key, default: &str| {
        env::var_os(key)
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(default))
    };
    let env = || {
        Some(Environment {
            vips: env::var_os("AXIS_NATIVE_VIPS_LIBRARY").map(PathBuf::from)?,
            onnx: env::var_os("AXIS_NATIVE_ONNX_LIBRARY").map(PathBuf::from)?,
            assets: env::var_os("AXIS_NATIVE_OCR_ASSETS").map(PathBuf::from)?,
        })
    };
    let config = env();
    let state = Arc::new(Submit {
        key: signing_key(std::env::var("NODE_ENV").as_deref() == Ok("production")),
        admin: std::env::var("ADMIN_GOOGLE_SUB")
            .ok()
            .filter(|s| !s.is_empty()),
        archive: path("ADMIN_ANALYTICS_SQLITE_PATH", "/data/admin-analytics.db"),
        players: path("SQLITE_PATH", "/data/players.db"),
        origin: configured_origin(),
        env: config,
        model: Mutex::default(),
        pending: Arc::new(Semaphore::new(2)),
    });
    let mut app = Router::new();
    if browser {
        let browser_routes = Router::new()
            .route(
                "/api/axis-league/match-submission",
                post(route)
                    .options(crate::axis_access::options_post)
                    .fallback(http::method_not_allowed),
            )
            .route("/api/axis-league/match-submission/", any(http::trailing))
            .with_state(state.clone());
        app = app.merge(browser_routes);
    }
    if discord {
        app = app.merge(discord::router(state.clone()));
    }
    if moderator {
        app = app.merge(moderation::router(state));
    }
    app
}
