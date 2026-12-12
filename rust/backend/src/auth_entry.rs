use crate::http;
use axum::{
    Json, Router,
    extract::State,
    http::{HeaderMap, HeaderValue, StatusCode},
    response::{IntoResponse, Response},
    routing::{any, get, post},
};
use serde_json::json;
use std::env;
use url::{Host, Url};

#[derive(Clone)]
struct EntryAuth {
    production: bool,
    public_base: Option<String>,
    google_client_id: Option<String>,
}
impl EntryAuth {
    fn new() -> Self {
        Self {
            production: env::var("NODE_ENV").as_deref() == Ok("production"),
            public_base: env::var("PUBLIC_BASE_URL")
                .ok()
                .filter(|value| !value.is_empty()),
            google_client_id: env::var("GOOGLE_CLIENT_ID")
                .ok()
                .filter(|value| !value.is_empty()),
        }
    }

    fn base(&self, headers: &HeaderMap) -> Option<String> {
        if let Some(raw) = &self.public_base {
            if raw.trim() != raw || raw.chars().any(|ch| ch.is_control()) {
                return None;
            }
            let url = Url::parse(raw).ok()?;
            if !matches!(url.scheme(), "https" | "http")
                || self.production && url.scheme() != "https"
                || url.host().is_none()
                || !url.username().is_empty()
                || url.password().is_some()
                || url.query().is_some()
                || url.fragment().is_some()
            {
                return None;
            }
            return Some(raw.trim_end_matches('/').to_owned());
        }
        // The public deployment pins its callback origin. Only loopback
        // development accepts the request host; forwarded origin is never read.
        if self.production {
            return None;
        }
        let host = headers.get("host")?.to_str().ok()?;
        let url = Url::parse(&format!("http://{host}")).ok()?;
        let local = match url.host()? {
            Host::Domain(domain) => domain == "localhost",
            Host::Ipv4(ip) => ip.is_loopback(),
            Host::Ipv6(ip) => ip.is_loopback(),
        };
        (local
            && url.path() == "/"
            && url.query().is_none()
            && url.fragment().is_none()
            && url.username().is_empty()
            && url.password().is_none())
        .then(|| url.origin().ascii_serialization())
    }
}

fn uncached(mut response: Response) -> Response {
    response
        .headers_mut()
        .insert("cache-control", HeaderValue::from_static("no-store"));
    response
}
fn unavailable() -> Response {
    uncached(
        (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({"error":"auth_unavailable"})),
        )
            .into_response(),
    )
}
fn make_redirect(url: Url) -> Option<Response> {
    let location = HeaderValue::from_str(url.as_str()).ok()?;
    Some(uncached(
        (StatusCode::TEMPORARY_REDIRECT, [("location", location)]).into_response(),
    ))
}
fn secure_state() -> Option<String> {
    // Use the existing OS-backed ring provider, not a local clock or PRNG.
    let mut bytes = [0u8; 16];
    rustls::crypto::ring::default_provider()
        .secure_random
        .fill(&mut bytes)
        .ok()?;
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    use std::fmt::Write as _;
    let mut out = String::with_capacity(36);
    for (i, byte) in bytes.iter().enumerate() {
        if matches!(i, 4 | 6 | 8 | 10) {
            out.push('-');
        }
        write!(&mut out, "{byte:02x}").ok()?;
    }
    Some(out)
}
async fn google(State(config): State<EntryAuth>, headers: HeaderMap) -> Response {
    let Some(base) = config.base(&headers) else {
        return unavailable();
    };
    let Some(id) = config.google_client_id else {
        return Url::parse(&base)
            .and_then(|url| url.join("/?auth_error=not_configured"))
            .ok()
            .and_then(make_redirect)
            .unwrap_or_else(unavailable);
    };
    let Some(state) = secure_state() else {
        return unavailable();
    };
    let Ok(mut url) = Url::parse("https://accounts.google.com/o/oauth2/v2/auth") else {
        return unavailable();
    };
    url.query_pairs_mut().extend_pairs([
        ("client_id", id.as_str()),
        ("redirect_uri", &format!("{base}/api/auth/google/callback")),
        ("response_type", "code"),
        ("scope", "openid email profile"),
        ("state", state.as_str()),
        ("access_type", "online"),
        ("prompt", "select_account"),
    ]);
    let expires = chrono::Utc::now() + chrono::Duration::minutes(10);
    let secure = if config.production { "Secure; " } else { "" };
    let cookie = format!(
        "oauth_state={state}; Path=/; Expires={}; Max-Age=600; {secure}HttpOnly; SameSite=lax",
        expires.format("%a, %d %b %Y %H:%M:%S GMT")
    );
    let (Some(mut response), Ok(cookie)) = (make_redirect(url), HeaderValue::from_str(&cookie))
    else {
        return unavailable();
    };
    response.headers_mut().insert("set-cookie", cookie);
    response
}
async fn logout() -> Response {
    let mut response = uncached(Json(json!({"ok":true})).into_response());
    response.headers_mut().insert(
        "set-cookie",
        HeaderValue::from_static("session=; Path=/; Expires=Thu, 01 Jan 1970 00:00:00 GMT"),
    );
    response
}
async fn logout_options() -> Response {
    let mut response = StatusCode::NO_CONTENT.into_response();
    response
        .headers_mut()
        .insert("allow", HeaderValue::from_static("OPTIONS, POST"));
    response
}

pub fn router() -> Router {
    Router::new()
        .route(
            "/api/auth/google",
            get(google)
                .options(http::options)
                .fallback(http::method_not_allowed),
        )
        .route("/api/auth/google/", any(http::trailing))
        .route(
            "/api/auth/logout",
            post(logout)
                .options(logout_options)
                .fallback(http::method_not_allowed),
        )
        .route("/api/auth/logout/", any(http::trailing))
        .with_state(EntryAuth::new())
}
