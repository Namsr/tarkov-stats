use super::auth_entry::{self, EntryAuth};
use crate::{config, http};
use axum::{
    Router,
    extract::{RawQuery, State},
    http::{HeaderMap, HeaderValue},
    response::Response,
    routing::{any, get},
};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use percent_encoding::percent_decode_str;
use ring::hmac;
use rusqlite::{Connection, OpenFlags, params};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{env, path::PathBuf, sync::Arc, time::Duration};
use tokio::sync::Semaphore;
use url::{Url, form_urlencoded};

const MONTH_SECONDS: i64 = 30 * 24 * 60 * 60;
const MAX_GOOGLE_BODY: usize = 64 * 1024;
const TOKEN: &str = "https://oauth2.googleapis.com/token";
const USERINFO: &str = "https://www.googleapis.com/oauth2/v3/userinfo";
const CLEAR_STATE: &str = "oauth_state=; Path=/; Expires=Thu, 01 Jan 1970 00:00:00 GMT";

#[derive(Deserialize)]
struct Identity {
    sub: String,
    email: Option<String>,
    name: Option<String>,
    picture: Option<String>,
}
#[derive(Clone, Deserialize, Serialize)]
pub(crate) struct User {
    pub(crate) sub: String,
    pub(crate) email: String,
    pub(crate) name: String,
    pub(crate) picture: String,
}
#[derive(Deserialize)]
struct Token {
    access_token: String,
}
struct Callback {
    config: EntryAuth,
    client: reqwest::Client,
    client_secret: Option<String>,
    signing: Option<hmac::Key>,
    fixture: Option<Url>,
    pending: Semaphore,
    telemetry: Arc<Telemetry>,
}

pub(crate) fn signing_key(production: bool) -> Option<hmac::Key> {
    env::var("AUTH_SECRET")
        .ok()
        .filter(|secret| !secret.is_empty() && (!production || secret.len() >= 32))
        .map(|secret| hmac::Key::new(hmac::HMAC_SHA256, secret.as_bytes()))
}
pub(crate) fn cookie(headers: &HeaderMap, name: &str) -> Option<String> {
    headers
        .get_all("cookie")
        .iter()
        .filter_map(|line| line.to_str().ok())
        .flat_map(|line| line.split(';'))
        .filter_map(|pair| {
            let (key, value) = pair.trim_start().split_once('=')?;
            if key != name {
                return None;
            }
            percent_decode_str(value)
                .decode_utf8()
                .ok()
                .map(|value| value.into_owned())
        })
        .next_back()
}
fn sign(key: &hmac::Key, user: &User, now: i64) -> String {
    let alg = URL_SAFE_NO_PAD.encode(br#"{"alg":"HS256"}"#);
    let claims = URL_SAFE_NO_PAD.encode(
        json!({
            "email":user.email, "name":user.name, "picture":user.picture,
            "sub":user.sub, "iat":now, "exp":now + MONTH_SECONDS,
        })
        .to_string(),
    );
    let prefix = format!("{alg}.{claims}");
    let tag = hmac::sign(key, prefix.as_bytes());
    format!("{prefix}.{}", URL_SAFE_NO_PAD.encode(tag.as_ref()))
}

pub(crate) fn valid_subject(sub: &str) -> bool {
    (1..=128).contains(&sub.len())
        && sub
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_')
}
pub(crate) struct Telemetry {
    path: PathBuf,
    admin: Option<String>,
    key: Option<hmac::Key>,
}
impl Telemetry {
    pub(crate) fn new() -> Arc<Self> {
        Arc::new(Self {
            path: env::var_os("ADMIN_ANALYTICS_SQLITE_PATH")
                .filter(|p| !p.is_empty())
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from("/data/admin-analytics.db")),
            admin: env::var("ADMIN_GOOGLE_SUB").ok().filter(|v| !v.is_empty()),
            key: env::var("ANALYTICS_HASH_SECRET")
                .ok()
                .filter(|v| !v.is_empty())
                .map(|secret| hmac::Key::new(hmac::HMAC_SHA256, secret.as_bytes())),
        })
    }

    pub(crate) fn is_admin(&self, sub: &str) -> bool {
        self.admin.as_deref() == Some(sub)
    }

    pub(crate) fn axis_role(&self, sub: &str) -> Option<&'static str> {
        let db = Connection::open_with_flags(
            &self.path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .ok()?;
        db.busy_timeout(Duration::from_millis(75)).ok()?;
        let role: String = db.query_row(
            "SELECT role FROM (SELECT 'moderator' AS role FROM axis_kda_editors WHERE google_sub=?1
              UNION ALL SELECT role FROM axis_match_roles WHERE google_sub=?1) LIMIT 1",
            [sub], |row| row.get(0),
        ).ok()?;
        match role.as_str() {
            "player" => Some("player"),
            "moderator" => Some("moderator"),
            _ => None,
        }
    }

    pub(crate) fn record(&self, user: &User, sign_in: bool, at: i64) -> rusqlite::Result<()> {
        if !valid_subject(&user.sub) {
            return Ok(());
        }
        let db = Connection::open_with_flags(
            &self.path,
            OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        db.busy_timeout(Duration::from_millis(75))?;
        let name = config::trim(&user.name);
        let visible =
            (!name.is_empty() && name != user.email && name.encode_utf16().count() <= 200)
                .then_some(name);
        // Keep the side effects independent and best-effort, as the Node route
        // does. The public callback may not initialize unrelated admin tables.
        let saved_identity = db.execute(
            "INSERT INTO axis_google_accounts (google_sub,name) VALUES (?1,?2)
              ON CONFLICT(google_sub) DO UPDATE SET name=excluded.name WHERE name IS NOT excluded.name",
            params![user.sub, visible],
        );
        let analytics = if let Some(key) = &self.key
            && !self.is_admin(&user.sub)
            && let Some(day) = chrono::DateTime::from_timestamp_millis(at)
        {
            use std::fmt::Write as _;
            let signed = hmac::sign(key, user.sub.as_bytes());
            let mut subject = String::with_capacity(64);
            for b in signed.as_ref() {
                let _ = write!(&mut subject, "{b:02x}");
            }
            db.execute(
                "INSERT INTO auth_activity_daily (day,subject_hash,sign_ins,activities) VALUES (?1,?2,?3,?4)
                 ON CONFLICT(day,subject_hash) DO UPDATE SET sign_ins=sign_ins+excluded.sign_ins,activities=activities+excluded.activities",
                params![day.format("%Y-%m-%d").to_string(), subject, sign_in as i64, (!sign_in) as i64],
            )
        } else {
            Ok(0)
        };
        saved_identity.and(analytics).map(drop)
    }
}

impl Callback {
    fn new(config: EntryAuth) -> Result<Self, Box<dyn std::error::Error>> {
        let fixture = env::var("RUST_AUTH_TEST_ORIGIN")
            .ok()
            .map(|raw| {
                let url = Url::parse(&raw)?;
                if env::var("RUST_API_BIND").as_deref() != Ok("127.0.0.1:0")
                    || url.scheme() != "http"
                    || url.host_str() != Some("127.0.0.1")
                    || url.port().is_none()
                    || url.path() != "/"
                    || url.query().is_some()
                    || url.fragment().is_some()
                    || !url.username().is_empty()
                    || url.password().is_some()
                {
                    return Err("auth fixture requires ephemeral loopback".into());
                }
                Ok::<_, Box<dyn std::error::Error>>(url)
            })
            .transpose()?;
        if rustls::crypto::CryptoProvider::get_default().is_none() {
            let _ = rustls::crypto::ring::default_provider().install_default();
        }
        let client = reqwest::Client::builder()
            .https_only(fixture.is_none())
            .timeout(Duration::from_secs(8))
            .redirect(reqwest::redirect::Policy::none())
            .build()?;
        Ok(Self {
            signing: signing_key(config.production),
            config,
            client,
            client_secret: env::var("GOOGLE_CLIENT_SECRET")
                .ok()
                .filter(|v| !v.is_empty()),
            fixture,
            pending: Semaphore::new(8),
            telemetry: Telemetry::new(),
        })
    }

    fn destination(&self, endpoint: &str) -> Option<Url> {
        let source = Url::parse(endpoint).ok()?;
        if let Some(fixture) = &self.fixture {
            let mut result = fixture.clone();
            result.set_path(source.path());
            Some(result)
        } else {
            Some(source)
        }
    }

    async fn user(&self, code: &str, redirect: &str) -> Option<User> {
        let id = self.config.google_client_id.as_deref()?;
        let secret = self.client_secret.as_deref()?;
        let payload = form_urlencoded::Serializer::new(String::new())
            .extend_pairs([
                ("code", code),
                ("client_id", id),
                ("client_secret", secret),
                ("redirect_uri", redirect),
                ("grant_type", "authorization_code"),
            ])
            .finish();
        let reply = self
            .client
            .post(self.destination(TOKEN)?)
            .header("content-type", "application/x-www-form-urlencoded")
            .body(payload)
            .send()
            .await
            .ok()?;
        let response: Token = google_json(reply).await?;
        if response.access_token.is_empty() || response.access_token.len() > 4096 {
            return None;
        }
        let reply = self
            .client
            .get(self.destination(USERINFO)?)
            .bearer_auth(response.access_token)
            .send()
            .await
            .ok()?;
        let received: Identity = google_json(reply).await?;
        if !valid_subject(&received.sub) {
            return None;
        }
        let name = received
            .name
            .or_else(|| received.email.clone())
            .unwrap_or_else(|| "Player".into());
        Some(User {
            sub: received.sub,
            name,
            email: received.email.unwrap_or_default(),
            picture: received.picture.unwrap_or_default(),
        })
    }
}

async fn google_json<T: serde::de::DeserializeOwned>(mut response: reqwest::Response) -> Option<T> {
    if !response.status().is_success()
        || response
            .content_length()
            .is_some_and(|size| size > MAX_GOOGLE_BODY as u64)
    {
        return None;
    }
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.ok()? {
        if body.len().saturating_add(chunk.len()) > MAX_GOOGLE_BODY {
            return None;
        }
        body.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&body).ok()
}

fn error_home(mut home: Url, error: &str, clear: bool) -> Response {
    home.query_pairs_mut().append_pair("auth_error", error);
    let mut response = auth_entry::make_redirect(home).unwrap_or_else(auth_entry::unavailable);
    if clear {
        response
            .headers_mut()
            .append("set-cookie", HeaderValue::from_static(CLEAR_STATE));
    }
    response
}

async fn callback(
    State(state): State<Arc<Callback>>,
    RawQuery(raw): RawQuery,
    headers: HeaderMap,
) -> Response {
    let Some(base) = state.config.base(&headers) else {
        return auth_entry::unavailable();
    };
    let Ok(home) = Url::parse(&base).and_then(|url| url.join("/")) else {
        return auth_entry::unavailable();
    };
    let values = config::query(raw.as_deref().unwrap_or_default());
    if let Some(error) = values.get("error").filter(|s| !s.is_empty()) {
        return error_home(home, error, false);
    }
    let Some(code) = values
        .get("code")
        .filter(|s| !s.is_empty() && s.len() <= 4096)
    else {
        return error_home(home, "invalid_state", false);
    };
    let Some(returned) = values
        .get("state")
        .filter(|s| !s.is_empty() && s.len() <= 128)
    else {
        return error_home(home, "invalid_state", false);
    };
    let Some(saved) = cookie(&headers, "oauth_state").filter(|s| !s.is_empty() && s.len() <= 128)
    else {
        return error_home(home, "invalid_state", false);
    };
    let compare = hmac::Key::new(hmac::HMAC_SHA256, b"tarkovstats.oauth_state.v1");
    let expected = hmac::sign(&compare, saved.as_bytes());
    if hmac::verify(&compare, returned.as_bytes(), expected.as_ref()).is_err() {
        return error_home(home, "invalid_state", false);
    }
    let (Some(key), Ok(_permit)) = (&state.signing, state.pending.try_acquire()) else {
        return error_home(home, "login_failed", true);
    };
    let Some(user) = state
        .user(code, &format!("{base}/api/auth/google/callback"))
        .await
    else {
        return error_home(home, "login_failed", true);
    };
    let now = crate::now_ms();
    let jwt = sign(key, &user, now / 1000);
    // Keep browser headers bounded before accepting the authenticated session.
    if jwt.len() > 3800 {
        return error_home(home, "login_failed", true);
    }
    let cookie =
        auth_entry::session_cookie("session", &jwt, MONTH_SECONDS, state.config.production);
    let cookie_value_present = crate::auth_callback::cookie(&headers, "app_oauth").is_some();
    let target =
        auth_entry::app_auth::callback_target(&headers, key, returned, &base).unwrap_or(home);
    let (Some(mut response), Some(cookie)) = (auth_entry::make_redirect(target), cookie) else {
        return auth_entry::unavailable();
    };
    let telemetry = state.telemetry.clone();
    let record = tokio::task::spawn_blocking(move || telemetry.record(&user, true, now));
    let _ = tokio::time::timeout(Duration::from_millis(180), record).await;
    response.headers_mut().append("set-cookie", cookie);
    if cookie_value_present {
        response.headers_mut().append(
            "set-cookie",
            HeaderValue::from_static(auth_entry::app_auth::CLEAR_COOKIE),
        );
    }
    response
        .headers_mut()
        .append("set-cookie", HeaderValue::from_static(CLEAR_STATE));
    response
}

pub(crate) fn router(config: EntryAuth) -> Result<Router, Box<dyn std::error::Error>> {
    let state = Arc::new(Callback::new(config)?);
    let me = crate::auth_me::router(state.config.production, state.telemetry.clone());
    let photo = crate::axis_match_photo::router(state.config.production);
    Ok(Router::new()
        .route(
            "/api/auth/google/callback",
            get(callback)
                .options(http::options)
                .fallback(http::method_not_allowed),
        )
        .route("/api/auth/google/callback/", any(http::trailing))
        .with_state(state)
        .merge(me)
        .merge(photo))
}
