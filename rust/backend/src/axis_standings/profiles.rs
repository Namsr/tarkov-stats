use super::{Axis, current_view};
use crate::{
    auth_callback::signing_key,
    auth_me::session_subject,
    axis_access::{allowed_mutation_origin, can_moderate},
    config, http,
    showcase_admin::{configured_origin, private},
};
use axum::{
    Router,
    body::to_bytes,
    extract::{Request, State},
    http::{HeaderMap, StatusCode},
    response::Response,
    routing::{any, get, post},
};
use ring::hmac;
use rusqlite::{Connection, OpenFlags, OptionalExtension, TransactionBehavior, params};
use serde_json::{Value, json};
use std::{
    env,
    sync::{Arc, LazyLock},
    time::Duration,
};
use url::{Origin, Url};

const BODY_MAX: usize = 16 * 1024;
static OWN_BASE: LazyLock<Url> =
    LazyLock::new(|| Url::parse("https://tarkovstats.ru").expect("fixed public URL"));
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Profile {
    aid: i64,
    mode: &'static str,
}
struct Change {
    discord: String,
    profile: Option<Profile>,
}
struct Links {
    axis: Arc<Axis>,
    key: Option<hmac::Key>,
    admin: Option<String>,
    origin: Option<Origin>,
}
fn error(status: StatusCode, text: &str) -> Response {
    private(status, json!({"error":text}))
}
fn unavailable() -> Response {
    error(StatusCode::SERVICE_UNAVAILABLE, "axis_league_unavailable")
}
fn parse_link(raw: &str) -> Option<Profile> {
    let s = raw.trim_matches(|c: char| c.is_whitespace() || c == '\u{feff}');
    if s.bytes().all(|c| c.is_ascii_digit()) {
        return config::player_id(s).map(|aid| Profile { aid, mode: "arena" });
    }
    let url = OWN_BASE.join(s).ok()?;
    if !matches!(url.scheme(), "http" | "https")
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return None;
    }
    let prefix = match url.host_str()? {
        "tarkovstats.ru"
        | "www.tarkovstats.ru"
        | "tarkovstats.online"
        | "www.tarkovstats.online"
        | "localhost"
        | "127.0.0.1" => "/player/",
        "tarkov.dev" | "www.tarkov.dev" => "/players/",
        _ => return None,
    };
    let tail = url.path().strip_prefix(prefix)?;
    let (mode, digits) = tail.strip_suffix('/').unwrap_or(tail).split_once('/')?;
    if !digits.bytes().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let mode = match mode {
        "regular" => "regular",
        "pve" => "pve",
        "arena" => "arena",
        "pvp-season" => "seasonal",
        _ => return None,
    };
    Some(Profile {
        aid: config::player_id(digits)?,
        mode,
    })
}
fn parse(data: &[u8]) -> Option<Change> {
    let body: Value =
        serde_json::from_slice(data.strip_prefix(b"\xef\xbb\xbf").unwrap_or(data)).ok()?;
    let discord = body.get("discordId")?.as_str()?;
    if !(1..=20).contains(&discord.len()) || !discord.bytes().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let link = body.get("profile")?;
    let profile = if link.is_null() {
        None
    } else {
        let text = link.as_str()?;
        if text.encode_utf16().count() > 400 {
            return None;
        }
        Some(parse_link(text)?)
    };
    Some(Change {
        discord: discord.into(),
        profile,
    })
}
enum Updated {
    Saved(Value),
    Invalid,
    Forbidden,
}
fn update(
    state: &Links,
    sub: &str,
    admin: bool,
    change: Change,
) -> Result<Updated, Box<dyn std::error::Error>> {
    let mut db = Connection::open_with_flags(
        &state.axis.path,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    db.busy_timeout(Duration::from_millis(250))?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    // Recheck the local role under the same lock that protects the change.
    if !admin && !can_moderate(&tx, sub) {
        return Ok(Updated::Forbidden);
    }
    let present=tx.query_row("SELECT EXISTS(SELECT 1 FROM axis_league_snapshot s, json_each(s.payload) p WHERE s.id=1 AND json_extract(p.value,'$.id')=?1)",[&change.discord],|r|r.get::<_,bool>(0))?;
    if !present {
        return Ok(Updated::Invalid);
    }
    if let Some(Profile { aid, mode }) = change.profile {
        let duplicate=tx.query_row("SELECT discord_id FROM axis_league_profiles WHERE aid=?1 AND mode=?2 AND discord_id<>?3",params![aid,mode,change.discord],|r|r.get::<_,String>(0)).optional()?;
        if duplicate.is_some() {
            return Ok(Updated::Invalid);
        }
        tx.execute(
            "INSERT INTO axis_league_profiles(discord_id,aid,mode) VALUES(?1,?2,?3)
                    ON CONFLICT(discord_id) DO UPDATE SET aid=excluded.aid,mode=excluded.mode",
            params![change.discord, aid, mode],
        )?;
    } else {
        tx.execute(
            "DELETE FROM axis_league_profiles WHERE discord_id=?1",
            [change.discord],
        )?;
    }
    let view = state.axis.read_db(&tx, crate::now_ms())?.body;
    tx.commit()?;
    Ok(Updated::Saved(view))
}
async fn route(State(state): State<Arc<Links>>, request: Request) -> Response {
    save(state, request, false).await
}
async fn admin_write(State(state): State<Arc<Links>>, request: Request) -> Response {
    save(state, request, true).await
}
async fn admin_read(State(state): State<Arc<Links>>, headers: HeaderMap) -> Response {
    let sub = state
        .key
        .as_ref()
        .and_then(|key| session_subject(key, &headers, crate::now_ms()));
    match sub {
        None => return error(StatusCode::UNAUTHORIZED, "admin_access_denied"),
        Some(sub) if state.admin.as_deref() != Some(&sub) => {
            return error(StatusCode::FORBIDDEN, "admin_access_denied");
        }
        _ => {}
    }
    match current_view(&state.axis).await {
        Some(view) => private(StatusCode::OK, view.body),
        None => unavailable(),
    }
}
async fn save(state: Arc<Links>, request: Request, admin_only: bool) -> Response {
    let Some(sub) = state
        .key
        .as_ref()
        .and_then(|key| session_subject(key, request.headers(), crate::now_ms()))
    else {
        return error(StatusCode::UNAUTHORIZED, "Unauthorized");
    };
    let admin = state.admin.as_deref() == Some(&sub);
    if admin_only && !admin {
        return error(StatusCode::FORBIDDEN, "Forbidden");
    }
    let Ok(permit) = state.axis.reader.clone().try_acquire_owned() else {
        return unavailable();
    };
    if !admin {
        let path = state.axis.path.clone();
        let id = sub.clone();
        let authorized = tokio::task::spawn_blocking(move || {
            Connection::open_with_flags(
                path,
                OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
            )
            .ok()
            .is_some_and(|db| can_moderate(&db, &id))
        })
        .await
        .unwrap_or(false);
        if !authorized {
            return error(StatusCode::FORBIDDEN, "Forbidden");
        }
    }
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
        to_bytes(request.into_body(), BODY_MAX),
    )
    .await
    .ok()
    .and_then(Result::ok)
    .and_then(|body| parse(&body)) else {
        return error(StatusCode::BAD_REQUEST, "invalid_profile");
    };
    // Finish this bounded SQLite transaction even if its HTTP client disconnects.
    let written = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        update(&state, &sub, admin, change).ok()
    })
    .await;
    match written.ok().flatten() {
        Some(Updated::Saved(data)) => private(StatusCode::OK, json!({"ok":true,"data":data})),
        Some(Updated::Invalid) => error(StatusCode::BAD_REQUEST, "invalid_or_duplicate_profile"),
        Some(Updated::Forbidden) => error(StatusCode::FORBIDDEN, "Forbidden"),
        _ => unavailable(),
    }
}
pub(super) fn router(axis: Arc<Axis>, production: bool) -> Router {
    Router::new()
        .route(
            "/api/axis-league/profiles",
            post(route)
                .options(crate::axis_access::options_post)
                .fallback(http::method_not_allowed),
        )
        .route("/api/axis-league/profiles/", any(http::trailing))
        .route(
            "/api/admin/axis-league",
            get(admin_read)
                .post(admin_write)
                .options(crate::axis_access::options_read_write)
                .fallback(http::method_not_allowed),
        )
        .route("/api/admin/axis-league/", any(http::trailing))
        .with_state(Arc::new(Links {
            axis,
            key: signing_key(production),
            admin: env::var("ADMIN_GOOGLE_SUB").ok().filter(|v| !v.is_empty()),
            origin: configured_origin(),
        }))
}
