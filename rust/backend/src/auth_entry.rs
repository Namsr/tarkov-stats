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
pub(crate) struct EntryAuth {
    pub(crate) production: bool,
    public_base: Option<String>,
    pub(crate) google_client_id: Option<String>,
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

    pub(crate) fn base(&self, headers: &HeaderMap) -> Option<String> {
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
pub(crate) fn unavailable() -> Response {
    uncached(
        (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({"error":"auth_unavailable"})),
        )
            .into_response(),
    )
}
pub(crate) fn make_redirect(url: Url) -> Option<Response> {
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
fn public_site_host(authority: &str) -> Option<&'static str> {
    let host = authority.strip_suffix(":443").unwrap_or(authority);
    [
        "tarkovstats.online",
        "tarkovstats.ru",
        "www.tarkovstats.online",
        "www.tarkovstats.ru",
    ]
    .into_iter()
    .find(|name| host.eq_ignore_ascii_case(name))
}

fn canonical_login_start(base: &str, headers: &HeaderMap) -> Option<Url> {
    let mut hosts = headers.get_all("host").iter();
    let request_host = public_site_host(hosts.next()?.to_str().ok()?)?;
    let configured = Url::parse(base).ok()?;
    let canonical_host = public_site_host(configured.host_str()?)?;
    if hosts.next().is_some()
        || request_host == canonical_host
        || configured.scheme() != "https"
        || configured.port_or_known_default() != Some(443)
    {
        return None;
    }
    Url::parse(&format!("{base}/api/auth/google")).ok()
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
    // A cookie minted on one public alias cannot accompany a callback on
    // the configured canonical host. Move just the entry request first, so
    // the existing host-only state cookie is minted by the callback's host.
    // Forwarded host headers never decide where OAuth starts or returns.
    if config.production
        && let Some(location) = canonical_login_start(&base, &headers)
    {
        return make_redirect(location).unwrap_or_else(unavailable);
    }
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
    let cookie = session_cookie("oauth_state", &state, 600, config.production);
    let (Some(mut response), Some(cookie)) = (make_redirect(url), cookie) else {
        return unavailable();
    };
    response.headers_mut().insert("set-cookie", cookie);
    response
}
pub(crate) fn session_cookie(
    name: &str,
    value: &str,
    age: i64,
    production: bool,
) -> Option<HeaderValue> {
    let expires = chrono::Utc::now() + chrono::Duration::seconds(age);
    let secure = if production { "Secure; " } else { "" };
    HeaderValue::from_str(&format!(
        "{name}={value}; Path=/; Expires={}; Max-Age={age}; {secure}HttpOnly; SameSite=lax",
        expires.format("%a, %d %b %Y %H:%M:%S GMT")
    ))
    .ok()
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

pub fn router() -> Result<Router, Box<dyn std::error::Error>> {
    let config = EntryAuth::new();
    Ok(Router::new()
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
        .with_state(config.clone())
        .merge(crate::auth_callback::router(config)?)
        .merge(crate::favorites::router()))
}

#[cfg(test)]
mod oauth_alias {
    use super::*;

    #[test]
    fn only_a_known_noncanonical_site_host_redirects_to_the_pinned_https_entry() {
        let canonical = "https://tarkovstats.online";
        let mut headers = HeaderMap::new();
        for alias in [
            "tarkovstats.ru",
            "www.tarkovstats.ru",
            "www.tarkovstats.online",
            "www.tarkovstats.online:443",
        ] {
            headers.insert("host", alias.parse().unwrap());
            headers.insert(
                "x-forwarded-host",
                HeaderValue::from_static("external.invalid"),
            );
            assert_eq!(
                canonical_login_start(canonical, &headers).unwrap().as_str(),
                "https://tarkovstats.online/api/auth/google"
            );
        }
        for other in [
            "tarkovstats.online",
            "localhost",
            "www.tarkovstats.online:444",
            "external.invalid",
        ] {
            headers.insert("host", other.parse().unwrap());
            headers.insert(
                "x-forwarded-host",
                HeaderValue::from_static("www.tarkovstats.ru"),
            );
            assert!(canonical_login_start(canonical, &headers).is_none());
        }
        headers.insert("host", HeaderValue::from_static("www.tarkovstats.ru"));
        for base in [
            "http://tarkovstats.online",
            "https://tarkovstats.online:8443",
            "https://external.invalid",
        ] {
            assert!(canonical_login_start(base, &headers).is_none());
        }
        headers.append("host", HeaderValue::from_static("www.tarkovstats.ru"));
        assert!(canonical_login_start(canonical, &headers).is_none());
    }
}
