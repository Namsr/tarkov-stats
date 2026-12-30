use super::{EntryAuth, google_response, session_cookie};
use crate::{
    auth_callback::{User, cookie, signing_key},
    auth_me::verify,
};
use axum::{
    Json, Router,
    body::Bytes,
    extract::{DefaultBodyLimit, Query, State},
    http::{HeaderMap, HeaderValue, StatusCode},
    response::{Html, IntoResponse, Response},
    routing::{get, post},
};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD as B64};
use ring::{
    digest, hmac,
    rand::{SecureRandom, SystemRandom},
};
use serde::Deserialize;
use serde_json::json;
use std::{
    collections::HashMap,
    net::IpAddr,
    sync::{Arc, Mutex},
};
use url::Url;

const REQUEST_TTL: i64 = 300;
const SESSION_TTL: i64 = 86400;
const MAX_PENDING: usize = 2048;
const MAX_SESSIONS: usize = 20000;
const BROWSER_PATH: &str = "/api/app/v2/auth/browser";
const SCOPE: &str = "app.profile.read";
pub(crate) const CLEAR_COOKIE: &str = "app_oauth=; Path=/; Max-Age=0; HttpOnly; SameSite=Lax";

fn random() -> Option<String> {
    let mut bytes = [0; 32];
    SystemRandom::new().fill(&mut bytes).ok()?;
    Some(B64.encode(bytes))
}

fn hash(s: &str) -> String {
    B64.encode(digest::digest(&digest::SHA256, s.as_bytes()))
}
fn valid_id(s: &str) -> bool {
    s.len() == 43
        && B64
            .decode(s)
            .is_ok_and(|bytes| bytes.len() == 32 && B64.encode(bytes) == s)
}
fn verifier_valid(s: &str) -> bool {
    (43..=128).contains(&s.len())
        && s.bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"-._~".contains(&c))
}
fn tag(key: &hmac::Key, kind: &str, a: &str, b: &str) -> String {
    B64.encode(hmac::sign(key, format!("tarkovstats.app.v2/{kind}/{a}/{b}").as_bytes()).as_ref())
}
fn tag_valid(key: &hmac::Key, kind: &str, a: &str, b: &str, value: &str) -> bool {
    B64.decode(value).is_ok_and(|sig| {
        hmac::verify(
            key,
            format!("tarkovstats.app.v2/{kind}/{a}/{b}").as_bytes(),
            &sig,
        )
        .is_ok()
    })
}
fn request_url(base: &str, request_id: &str) -> Option<Url> {
    let mut url = Url::parse(base).ok()?.join(BROWSER_PATH).ok()?;
    url.query_pairs_mut().append_pair("request_id", request_id);
    Some(url)
}
pub(super) fn oauth_cookie(production: bool, request: &str, state: &str) -> Option<HeaderValue> {
    if !valid_id(request) {
        return None;
    }
    let key = signing_key(production)?;
    let value = format!("{request}.{}", tag(&key, "oauth", request, state));
    session_cookie("app_oauth", &value, REQUEST_TTL, production)
}
pub(crate) fn callback_target(
    headers: &HeaderMap,
    key: &hmac::Key,
    state: &str,
    base: &str,
) -> Option<Url> {
    let value = cookie(headers, "app_oauth")?;
    let (request, mac) = value.split_once('.')?;
    if !valid_id(request) || !tag_valid(key, "oauth", request, state, mac) {
        return None;
    }
    request_url(base, request)
}
fn common(mut response: Response) -> Response {
    let headers = response.headers_mut();
    for (name, value) in [
        ("cache-control", "no-store"),
        ("referrer-policy", "no-referrer"),
        ("x-content-type-options", "nosniff"),
        ("x-frame-options", "DENY"),
        (
            "content-security-policy",
            "default-src 'none'; form-action 'self'; frame-ancestors 'none'; base-uri 'none'",
        ),
    ] {
        headers.insert(name, HeaderValue::from_static(value));
    }
    response
}
fn reply(status: StatusCode, data: serde_json::Value) -> Response {
    common((status, Json(data)).into_response())
}
fn error(status: StatusCode, code: &str) -> Response {
    reply(status, json!({"error":code}))
}
fn page(status: StatusCode, inner: &str) -> Response {
    common((status,Html(format!("<!doctype html><html lang=\"en\"><meta charset=\"utf-8\"><title>TarkovStats APP</title><body><main>{inner}</main></body></html>"))).into_response())
}
fn escape_html(s: &str) -> String {
    s.chars()
        .take(100)
        .flat_map(|c| match c {
            '&' => "&amp;".chars().collect::<Vec<_>>(),
            '<' => "&lt;".chars().collect(),
            '>' => "&gt;".chars().collect(),
            '"' => "&quot;".chars().collect(),
            '\'' => "&#39;".chars().collect(),
            _ => vec![c],
        })
        .collect()
}
fn confirmation(id: &str) -> String {
    digest::digest(&digest::SHA256, id.as_bytes()).as_ref()[..4]
        .iter()
        .map(|b| format!("{b:02X}"))
        .collect()
}
struct Pending {
    challenge: String,
    expires: i64,
    user: Option<User>,
    last_poll: Option<i64>,
}
struct Session {
    expires: i64,
    user: User,
}
#[derive(Default)]
struct Rate {
    window: i64,
    total: usize,
    sources: HashMap<String, usize>,
}
impl Rate {
    fn allow(&mut self, source: String, now: i64, global: usize, per_source: usize) -> bool {
        let window = now / 60;
        if self.window != window {
            self.window = window;
            self.total = 0;
            self.sources.clear();
        }
        if self.total >= global {
            return false;
        }
        if !self.sources.contains_key(&source) && self.sources.len() >= 4096 {
            return false;
        }
        let count = self.sources.entry(source).or_default();
        if *count >= per_source {
            return false;
        }
        *count += 1;
        self.total += 1;
        true
    }
}
// The only accepted source is the reverse-proxy-overwritten trusted header
// (default X-Real-IP). Untrusted X-Forwarded-For and arbitrary identifiers
// are ignored; missing, multiple, or malformed IP values share one bucket.
pub(crate) fn source(headers: &HeaderMap, trusted: &str) -> String {
    let Some(header) = headers.get_all(trusted).iter().next() else {
        return "unknown".into();
    };
    if headers.get_all(trusted).iter().count() != 1 {
        return "unknown".into();
    }
    let Some(ip) = header.to_str().ok().and_then(|s| s.parse::<IpAddr>().ok()) else {
        return "unknown".into();
    };
    match ip {
        IpAddr::V4(v) => v.to_string(),
        IpAddr::V6(v) => {
            if let Some(v4) = v.to_ipv4_mapped() {
                return v4.to_string();
            }
            let segments = v.segments();
            format!(
                "{:x}:{:x}:{:x}:{:x}::/64",
                segments[0], segments[1], segments[2], segments[3]
            )
        }
    }
}
fn throttled(wait: u64) -> Response {
    let mut r = error(StatusCode::TOO_MANY_REQUESTS, "rate_limited");
    if let Ok(value) = HeaderValue::from_str(&wait.to_string()) {
        r.headers_mut().insert("retry-after", value);
    }
    r
}
#[derive(Default)]
struct Store {
    pending: HashMap<String, Pending>,
    sessions: HashMap<String, Session>,
    start_rate: Rate,
    poll_rate: Rate,
}
impl Store {
    fn prune(&mut self, now: i64) {
        self.pending.retain(|_, x| x.expires > now);
        self.sessions.retain(|_, x| x.expires > now);
    }
    fn begin(&mut self, challenge: String, now: i64) -> Option<String> {
        self.prune(now);
        if self.pending.len() >= MAX_PENDING {
            return None;
        }
        let id = random()?;
        self.pending.insert(
            id.clone(),
            Pending {
                challenge,
                expires: now + REQUEST_TTL,
                user: None,
                last_poll: None,
            },
        );
        Some(id)
    }
    fn approve(&mut self, id: &str, user: User, now: i64) -> bool {
        let Some(entry) = self.pending.get_mut(id) else {
            return false;
        };
        if entry.expires <= now || entry.user.is_some() {
            return false;
        }
        entry.user = Some(user);
        true
    }
    fn exchange(
        &mut self,
        id: &str,
        verifier: &str,
        now: i64,
    ) -> Result<(String, String), StatusCode> {
        self.prune(now);
        let entry = self.pending.get_mut(id).ok_or(StatusCode::GONE)?;
        if hash(verifier) != entry.challenge {
            return Err(StatusCode::NOT_FOUND);
        }
        if entry.last_poll.is_some_and(|last| now <= last) {
            return Err(StatusCode::TOO_MANY_REQUESTS);
        }
        entry.last_poll = Some(now);
        let user = entry.user.clone().ok_or(StatusCode::ACCEPTED)?;
        if self.sessions.len() >= MAX_SESSIONS {
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
        let token = format!("app2_{}", random().ok_or(StatusCode::SERVICE_UNAVAILABLE)?);
        self.pending.remove(id);
        let name = display_name(&user);
        self.sessions.insert(
            hash(&token),
            Session {
                expires: now + SESSION_TTL,
                user,
            },
        );
        Ok((token, name))
    }
}
struct AppAuth {
    config: EntryAuth,
    key: Option<hmac::Key>,
    store: Mutex<Store>,
    trusted: String,
}
fn now() -> i64 {
    crate::now_ms() / 1000
}
fn display_name(user: &User) -> String {
    // Do not return an e-mail address merely because web OAuth used it as display-name fallback.
    if user.name == user.email || user.name.contains('@') {
        "Player".into()
    } else {
        user.name
            .chars()
            .filter(|c| !c.is_control())
            .take(100)
            .collect()
    }
}
fn web_user(state: &AppAuth, headers: &HeaderMap) -> Option<(User, String)> {
    let key = state.key.as_ref()?;
    let jwt = cookie(headers, "session")?;
    Some((verify(key, &jwt, now())?, jwt))
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Start {
    version: u32,
    challenge: String,
}
async fn start(
    State(state): State<Arc<AppAuth>>,
    headers: HeaderMap,
    Json(input): Json<Start>,
) -> Response {
    if input.version != 2 || !valid_id(&input.challenge) {
        return error(StatusCode::BAD_REQUEST, "invalid_request");
    }
    if state.key.is_none() || state.config.google_client_id.is_none() {
        return error(StatusCode::SERVICE_UNAVAILABLE, "auth_unavailable");
    }
    let Some(base) = state.config.base(&headers) else {
        return error(StatusCode::SERVICE_UNAVAILABLE, "auth_unavailable");
    };
    let Ok(mut store) = state.store.lock() else {
        return error(StatusCode::SERVICE_UNAVAILABLE, "auth_unavailable");
    };
    if !store
        .start_rate
        .allow(source(&headers, &state.trusted), now(), 240, 8)
    {
        return throttled(60);
    }
    let Some(id) = store.begin(input.challenge, now()) else {
        return throttled(60);
    };
    let Some(url) = request_url(&base, &id) else {
        return error(StatusCode::SERVICE_UNAVAILABLE, "auth_unavailable");
    };
    reply(
        StatusCode::OK,
        json!({"request_id":id,"browser_url":url.to_string(),"confirmation_code":confirmation(&id),"expires_in":REQUEST_TTL}),
    )
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Browser {
    request_id: String,
}
async fn browser(
    State(state): State<Arc<AppAuth>>,
    headers: HeaderMap,
    Query(query): Query<Browser>,
) -> Response {
    let id = query.request_id;
    if !valid_id(&id) {
        return page(StatusCode::BAD_REQUEST, "Invalid request.");
    }
    {
        let Ok(store) = state.store.lock() else {
            return page(StatusCode::SERVICE_UNAVAILABLE, "Service unavailable.");
        };
        if !store
            .pending
            .get(&id)
            .is_some_and(|p| p.expires > now() && p.user.is_none())
        {
            return page(
                StatusCode::GONE,
                "This request has expired or has already been used.",
            );
        }
    }
    let Some((user, jwt)) = web_user(&state, &headers) else {
        return common(google_response(state.config.clone(), headers, Some(&id)));
    };
    let Some(key) = state.key.as_ref() else {
        return page(StatusCode::SERVICE_UNAVAILABLE, "Service unavailable.");
    };
    let csrf = tag(key, "confirm", &id, &jwt);
    page(
        StatusCode::OK,
        &format!(
            "<h1>Connect TarkovStats APP</h1><p>Signed in as <b>{}</b>.</p><p>Only approve if you started this request in your own app and the code matches: <strong>{}</strong>.</p><p>This grants limited access to your TarkovStats profile. It does not enable sending raid statistics.</p><form method=\"post\" action=\"{}\"><input type=\"hidden\" name=\"request_id\" value=\"{}\"><input type=\"hidden\" name=\"csrf\" value=\"{}\"><button type=\"submit\">Confirm connection</button></form><p>If you did not initiate this request, close this tab.</p>",
            escape_html(&display_name(&user)),
            confirmation(&id),
            BROWSER_PATH,
            id,
            csrf
        ),
    )
}
async fn approve(State(state): State<Arc<AppAuth>>, headers: HeaderMap, body: Bytes) -> Response {
    let Some(key) = state.key.as_ref() else {
        return page(StatusCode::SERVICE_UNAVAILABLE, "Service unavailable.");
    };
    let Some((user, jwt)) = web_user(&state, &headers) else {
        return page(StatusCode::UNAUTHORIZED, "Sign in again.");
    };
    let Some(base) = state
        .config
        .base(&headers)
        .and_then(|b| Url::parse(&b).ok())
    else {
        return page(StatusCode::BAD_REQUEST, "Invalid origin.");
    };
    if headers.get("origin").and_then(|s| s.to_str().ok())
        != Some(base.origin().ascii_serialization().as_str())
        || headers
            .get("content-type")
            .and_then(|s| s.to_str().ok())
            .is_none_or(|s| !s.starts_with("application/x-www-form-urlencoded"))
    {
        return page(StatusCode::FORBIDDEN, "Invalid origin.");
    }
    let vals: Vec<_> = url::form_urlencoded::parse(&body).collect();
    if vals.len() != 2 {
        return page(StatusCode::BAD_REQUEST, "Invalid request.");
    }
    let (Some((_, id)), Some((_, csrf))) = (
        vals.iter().find(|(k, _)| k == "request_id"),
        vals.iter().find(|(k, _)| k == "csrf"),
    ) else {
        return page(StatusCode::BAD_REQUEST, "Invalid request.");
    };
    if !valid_id(id) || !tag_valid(key, "confirm", id, &jwt, csrf) {
        return page(StatusCode::FORBIDDEN, "Invalid confirmation.");
    }
    let Ok(mut store) = state.store.lock() else {
        return page(StatusCode::SERVICE_UNAVAILABLE, "Service unavailable.");
    };
    if !store.approve(id, user, now()) {
        return page(
            StatusCode::GONE,
            "This request has expired or has already been used.",
        );
    }
    page(
        StatusCode::OK,
        "<h1>Connected</h1><p>Return to TarkovStats APP. You can close this tab.</p>",
    )
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Poll {
    version: u32,
    request_id: String,
    verifier: String,
}
async fn poll(
    State(state): State<Arc<AppAuth>>,
    headers: HeaderMap,
    Json(input): Json<Poll>,
) -> Response {
    if input.version != 2 || !valid_id(&input.request_id) || !verifier_valid(&input.verifier) {
        return error(StatusCode::BAD_REQUEST, "invalid_request");
    }
    let Ok(mut store) = state.store.lock() else {
        return error(StatusCode::SERVICE_UNAVAILABLE, "auth_unavailable");
    };
    if !store
        .poll_rate
        .allow(source(&headers, &state.trusted), now(), 12000, 180)
    {
        return throttled(60);
    }
    match store.exchange(&input.request_id, &input.verifier, now()) {
        Ok((token, name)) => reply(
            StatusCode::OK,
            json!({"access_token":token,"expires_in":SESSION_TTL,"scope":SCOPE,"user":{"name":name}}),
        ),
        Err(StatusCode::ACCEPTED) => reply(StatusCode::ACCEPTED, json!({"status":"pending"})),
        Err(StatusCode::TOO_MANY_REQUESTS) => throttled(2),
        Err(status) => error(status, "not_available"),
    }
}
fn auth_token(headers: &HeaderMap) -> Option<&str> {
    let value = headers
        .get("authorization")?
        .to_str()
        .ok()?
        .strip_prefix("Bearer ")?;
    valid_id(value.strip_prefix("app2_")?).then_some(value)
}
async fn me(State(state): State<Arc<AppAuth>>, headers: HeaderMap) -> Response {
    let Some(token) = auth_token(&headers) else {
        return error(StatusCode::UNAUTHORIZED, "auth_required");
    };
    let Ok(mut store) = state.store.lock() else {
        return error(StatusCode::SERVICE_UNAVAILABLE, "auth_unavailable");
    };
    store.prune(now());
    let Some(session) = store.sessions.get(&hash(token)) else {
        return error(StatusCode::UNAUTHORIZED, "auth_required");
    };
    reply(
        StatusCode::OK,
        json!({"user":{"name":display_name(&session.user)},"scope":SCOPE,"linked_profile":null}),
    )
}
async fn logout(State(state): State<Arc<AppAuth>>, headers: HeaderMap) -> Response {
    let Some(token) = auth_token(&headers) else {
        return error(StatusCode::UNAUTHORIZED, "auth_required");
    };
    let Ok(mut store) = state.store.lock() else {
        return error(StatusCode::SERVICE_UNAVAILABLE, "auth_unavailable");
    };
    store.sessions.remove(&hash(token));
    common(StatusCode::NO_CONTENT.into_response())
}
fn desktop_enabled(flag: Option<&str>) -> bool {
    flag == Some("1")
}

pub(super) fn router(config: EntryAuth) -> Router {
    // Independent rollout gate: never alter existing browser Google login when disabled.
    if !desktop_enabled(std::env::var("APP_DESKTOP_AUTH_ENABLED").ok().as_deref()) {
        return Router::new();
    }
    let key = signing_key(config.production);
    Router::new()
        .route("/api/app/v2/auth/start", post(start))
        .route(BROWSER_PATH, get(browser).post(approve))
        .route("/api/app/v2/auth/poll", post(poll))
        .route("/api/app/v2/auth/me", get(me))
        .route("/api/app/v2/auth/logout", post(logout))
        .layer(DefaultBodyLimit::max(2048))
        .with_state(Arc::new(AppAuth {
            config,
            key,
            store: Mutex::new(Store::default()),
            trusted: crate::config::trusted_ip_header(
                std::env::var("TRUSTED_IP_HEADER").ok().as_deref(),
            ),
        }))
}

#[cfg(test)]
mod tests {
    use super::*;
    fn user() -> User {
        User {
            sub: "synthetic123".into(),
            email: "secret@example.test".into(),
            name: "Synthetic".into(),
            picture: "secret".into(),
        }
    }
    #[test]
    fn exchange_requires_verifier_and_consent_and_is_single_use() {
        let verifier = "v".repeat(43);
        let mut store = Store::default();
        let id = store.begin(hash(&verifier), 0).unwrap();
        assert_eq!(
            store.exchange(&id, &"x".repeat(43), 1),
            Err(StatusCode::NOT_FOUND)
        );
        assert_eq!(store.exchange(&id, &verifier, 2), Err(StatusCode::ACCEPTED));
        assert_eq!(
            store.exchange(&id, &verifier, 2),
            Err(StatusCode::TOO_MANY_REQUESTS)
        );
        assert!(store.approve(&id, user(), 3));
        assert!(!store.approve(&id, user(), 4));
        let (token, name) = store.exchange(&id, &verifier, 4).unwrap();
        assert!(token.starts_with("app2_"));
        assert_eq!(name, "Synthetic");
        assert!(!store.sessions.contains_key(&token));
        assert!(store.sessions.contains_key(&hash(&token)));
        assert_eq!(store.exchange(&id, &verifier, 5), Err(StatusCode::GONE));
        store.prune(SESSION_TTL + 4);
        assert!(store.sessions.is_empty());
    }
    #[test]
    fn rate_bounds_and_trusted_source() {
        let mut h = HeaderMap::new();
        h.insert("x-forwarded-for", HeaderValue::from_static("1.2.3.4"));
        assert_eq!(source(&h, "x-real-ip"), "unknown");
        h.insert("x-real-ip", HeaderValue::from_static("2001:db8::1"));
        assert_eq!(source(&h, "x-real-ip"), "2001:db8:0:0::/64");
        h.append("x-real-ip", HeaderValue::from_static("5.6.7.8"));
        assert_eq!(source(&h, "x-real-ip"), "unknown");
        let mut rate = Rate::default();
        assert!(rate.allow("a".into(), 0, 3, 1));
        assert!(!rate.allow("a".into(), 0, 3, 1));
        assert!(rate.allow("b".into(), 0, 3, 1));
        assert!(rate.allow("c".into(), 0, 3, 1));
        assert!(!rate.allow("d".into(), 0, 3, 1));
        assert!(rate.allow("a".into(), 60, 3, 1));
    }
    #[test]
    fn desktop_auth_gate_is_explicit() {
        assert!(!desktop_enabled(None));
        assert!(!desktop_enabled(Some("0")));
        assert!(!desktop_enabled(Some("true")));
        assert!(!desktop_enabled(Some("")));
        assert!(desktop_enabled(Some("1")));
    }
    #[test]
    fn expired_request_cannot_approve() {
        let mut s = Store::default();
        let v = "v".repeat(43);
        let id = s.begin(hash(&v), 0).unwrap();
        assert!(!s.approve(&id, user(), REQUEST_TTL));
        assert_eq!(s.exchange(&id, &v, REQUEST_TTL), Err(StatusCode::GONE));
    }
    #[test]
    fn callback_context_is_bound_to_state_and_fixed_origin() {
        let key = hmac::Key::new(hmac::HMAC_SHA256, b"synthetic only");
        let id = random().unwrap();
        let mac = tag(&key, "oauth", &id, "state-one");
        let mut h = HeaderMap::new();
        h.insert(
            "cookie",
            HeaderValue::from_str(&format!("app_oauth={id}.{mac}")).unwrap(),
        );
        assert!(callback_target(&h, &key, "state-two", "https://example.test").is_none());
        let target = callback_target(&h, &key, "state-one", "https://example.test").unwrap();
        assert_eq!(target.host_str(), Some("example.test"));
        assert_eq!(target.path(), BROWSER_PATH);
        assert!(
            callback_target(&h, &key, "state-one", "https://example.test")
                .unwrap()
                .query()
                .unwrap()
                .contains(&id)
        );
    }
}
