use std::{
    collections::{HashMap, HashSet, VecDeque},
    env, io,
    net::{IpAddr, SocketAddr},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use axum::{
    body::{Body, to_bytes},
    extract::{Request, State},
    http::{HeaderMap, HeaderValue, Method, StatusCode},
    response::{IntoResponse, Response},
};
use base64::{
    Engine as _,
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
};
use ring::{
    hmac,
    rand::{SecureRandom, SystemRandom},
};
use serde::Deserialize;
use tokio::{net::TcpListener, sync::Semaphore};
use url::Url;

mod dns;

const HOSTS: [&str; 4] = [
    "tarkovstats.online",
    "www.tarkovstats.online",
    "tarkovstats.ru",
    "www.tarkovstats.ru",
];
const CHALLENGE: &str = "/__profile-check";
const COOKIE: &str = "__Host-profile_pass";
const ACTION: &str = "profile_check";
const PROVIDER: &str = "https://challenges.cloudflare.com";
const TEMPLATE: &str = include_str!("profile_admission/challenge.html");

struct Settings {
    site_key: String,
    upstream: hmac::Key,
    signing: hmac::Key,
    hosts: HashSet<String>,
    bind: SocketAddr,
}

fn config_error() -> io::Error {
    io::Error::other("profile admission configuration")
}

fn key(name: &str) -> io::Result<Vec<u8>> {
    let source = env::var(name).map_err(|_| config_error())?;
    if source.len() != 64 || !source.bytes().all(|v| v.is_ascii_hexdigit()) {
        return Err(config_error());
    }
    source
        .as_bytes()
        .as_chunks::<2>()
        .0
        .iter()
        .map(|p| {
            u8::from_str_radix(std::str::from_utf8(p).map_err(|_| config_error())?, 16)
                .map_err(|_| config_error())
        })
        .collect()
}

fn provider_key(name: &str, max: usize) -> io::Result<String> {
    let value = env::var(name).map_err(|_| config_error())?;
    if !(16..=max).contains(&value.len())
        || !value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        || value.get(1..12) == Some("x0000000000")
    {
        return Err(config_error());
    }
    Ok(value)
}

impl Settings {
    fn load() -> io::Result<Self> {
        let proxy = key("PROFILE_ADMISSION_PROXY_KEY")?;
        let signing = key("PROFILE_CHALLENGE_SIGNING_KEY")?;
        if proxy == signing {
            return Err(config_error());
        }
        let hosts: HashSet<_> = env::var("PROFILE_CHALLENGE_HOSTS")
            .unwrap_or_else(|_| HOSTS[..2].join(","))
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect();
        if hosts.iter().any(|h| !HOSTS.contains(&h.as_str())) {
            return Err(config_error());
        }
        Ok(Self {
            site_key: provider_key("TURNSTILE_SITE_KEY", 100)?,
            upstream: hmac::Key::new(hmac::HMAC_SHA256, &proxy),
            signing: hmac::Key::new(hmac::HMAC_SHA256, &signing),
            hosts,
            bind: env::var("PROFILE_ADMISSION_BIND")
                .unwrap_or_else(|_| "127.0.0.1:3119".into())
                .parse()
                .map_err(|_| config_error())?,
        })
    }

    fn authenticated_proxy(&self, headers: &HeaderMap) -> bool {
        // Caddy sends a constant authentication tag from its private environment,
        // never an incoming client header. The signing key is unrelated.
        header(headers, "x-profile-proxy-auth")
            .filter(|value| value.len() == 43)
            .and_then(|value| URL_SAFE_NO_PAD.decode(value).ok())
            .is_some_and(|tag| {
                hmac::verify(
                    &self.upstream,
                    b"tarkovstats-profile-admission-proxy-v1",
                    &tag,
                )
                .is_ok()
            })
    }
}

struct LimitEntry {
    credit: f64,
    at: Instant,
}

#[derive(Default)]
struct Buckets {
    by_ip: HashMap<IpAddr, LimitEntry>,
    inserted: VecDeque<IpAddr>,
}

impl Buckets {
    fn take(&mut self, ip: IpAddr, now: Instant, rate: f64, burst: f64) -> bool {
        if let Some(item) = self.by_ip.get_mut(&ip) {
            item.credit = (item.credit
                + now.saturating_duration_since(item.at).as_secs_f64() * rate)
                .min(burst);
            item.at = now;
            if item.credit < 1.0 {
                return false;
            }
            item.credit -= 1.0;
        } else {
            if self.by_ip.len() == 50_000
                && let Some(old) = self.inserted.pop_front()
            {
                self.by_ip.remove(&old);
            }
            self.inserted.push_back(ip);
            self.by_ip.insert(
                ip,
                LimitEntry {
                    credit: burst - 1.0,
                    at: now,
                },
            );
        }
        true
    }

    fn sweep(&mut self, now: Instant) {
        self.by_ip
            .retain(|_, v| now.saturating_duration_since(v.at) < Duration::from_secs(60));
        self.inserted.retain(|ip| self.by_ip.contains_key(ip));
    }
}

#[derive(Default)]
struct Window {
    marks: VecDeque<Instant>,
    hold: Option<Instant>,
}

impl Window {
    fn active(&self, now: Instant) -> bool {
        self.hold.is_some_and(|end| now < end)
    }

    fn register(&mut self, now: Instant, max: usize) {
        while self
            .marks
            .front()
            .is_some_and(|at| now.saturating_duration_since(*at) >= Duration::from_secs(10))
        {
            self.marks.pop_front();
        }
        self.marks.push_back(now);
        if self.marks.len() >= max {
            self.hold = Some(now + Duration::from_secs(60));
            self.marks.clear();
        }
    }
}

#[derive(Default)]
struct Limits {
    clients: Buckets,
    verification: Buckets,
    page: Window,
    api: Window,
    checks: u16,
}

struct App {
    settings: Settings,
    limits: Mutex<Limits>,
    slots: Semaphore,
    bot: dns::Verifier,
    verify_client: reqwest::Client,
    verify_url: Url,
    verify_secret: String,
}

fn header<'a>(headers: &'a HeaderMap, name: &'static str) -> Option<&'a str> {
    let mut values = headers.get_all(name).iter();
    let value = values.next()?.to_str().ok()?;
    values.next().is_none().then_some(value)
}

fn validated_target(value: &str) -> Option<(Url, String)> {
    if !value.starts_with('/')
        || value.starts_with("//")
        || value.len() > 2048
        || value.bytes().any(|b| b <= b' ' || b == 127 || b == b'\\')
    {
        return None;
    }
    let base = Url::parse("https://tarkovstats.online").ok()?;
    let parsed = base.join(value).ok()?;
    let path = parsed.path().to_ascii_lowercase();
    if path == "/player" || path.starts_with("/player/") {
        let original = value.to_ascii_lowercase();
        if original != "/player"
            && !original.starts_with("/player/")
            && !original.starts_with("/player?")
        {
            return None;
        }
    }
    Some((parsed, path))
}

fn profile_path(value: &str) -> Option<String> {
    let (mut parsed, path) = validated_target(value)?;
    if path != "/player" && !path.starts_with("/player/") {
        return None;
    }
    // URLSearchParams reserializes once _rsc is actually removed.
    if parsed.query_pairs().any(|(k, _)| k == "_rsc") {
        let kept: Vec<_> = parsed
            .query_pairs()
            .filter(|(k, _)| k != "_rsc")
            .map(|(k, v)| (k.into_owned(), v.into_owned()))
            .collect();
        parsed.set_query(None);
        if !kept.is_empty() {
            parsed.query_pairs_mut().extend_pairs(kept);
        }
    }
    let mut target = parsed.path().to_owned();
    if let Some(query) = parsed.query().filter(|q| !q.is_empty()) {
        target.push('?');
        target.push_str(query);
    }
    Some(target)
}

fn expiry_input(host: &str, ip: &str, expiry: &str) -> String {
    format!("{host}:{ip}:{expiry}")
}

fn pass(key: &hmac::Key, headers: &HeaderMap, host: &str, ip: &str) -> bool {
    let Some(token) = header(headers, "cookie").and_then(|cookies| {
        cookies
            .split(';')
            .map(str::trim_start)
            .find_map(|v| v.strip_prefix(COOKIE)?.strip_prefix('='))
    }) else {
        return false;
    };
    let Some((expiry, signature)) = token.split_once('.') else {
        return false;
    };
    if expiry.len() != 10
        || !expiry.bytes().all(|b| b.is_ascii_digit())
        || signature.len() != 43
        || !expiry
            .parse::<i64>()
            .is_ok_and(|value| value > crate::now_ms() / 1000)
    {
        return false;
    }
    URL_SAFE_NO_PAD.decode(signature).is_ok_and(|signature| {
        hmac::verify(key, expiry_input(host, ip, expiry).as_bytes(), &signature).is_ok()
    })
}

fn signed_cookie(key: &hmac::Key, host: &str, ip: &str) -> String {
    let expiry = (crate::now_ms() / 1000 + 7200).to_string();
    let signature = URL_SAFE_NO_PAD
        .encode(hmac::sign(key, expiry_input(host, ip, &expiry).as_bytes()).as_ref());
    format!("{COOKIE}={expiry}.{signature}; Path=/; Secure; HttpOnly; SameSite=Lax")
}

fn escape(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

fn return_link(target: &str) -> String {
    let mut value = String::new();
    for b in target.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&b) {
            value.push(char::from(b));
        } else {
            use std::fmt::Write;
            let _ = write!(value, "%{b:02X}");
        }
    }
    format!("{CHALLENGE}?return={value}")
}

fn redirect(status: StatusCode, target: &str) -> Response {
    match HeaderValue::from_str(target) {
        Ok(value) => (status, [("location", value)]).into_response(),
        Err(_) => StatusCode::BAD_REQUEST.into_response(),
    }
}

fn limited() -> Response {
    (StatusCode::TOO_MANY_REQUESTS, [("retry-after", "10")]).into_response()
}

fn challenge(app: &App, headers: &HeaderMap, target: &str, status: StatusCode) -> Response {
    let mut nonce = [0; 18];
    if SystemRandom::new().fill(&mut nonce).is_err() {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    }
    let nonce = STANDARD.encode(nonce);
    let lang = header(headers, "accept-language")
        .unwrap_or("")
        .to_ascii_lowercase();
    let ru = lang.strip_prefix("ru").is_some_and(|rest| {
        rest.is_empty()
            || rest
                .as_bytes()
                .first()
                .is_some_and(|v| !v.is_ascii_alphanumeric())
    });
    let text = if ru {
        [
            "ru",
            "Проверка браузера",
            "Подождите, пока мы проверим браузер и откроем профиль.",
            "Проверка не завершилась. Попробуйте ещё раз.",
            "Для проверки нужен JavaScript.",
            "Повторить проверку",
            "На главную",
            "Не удалось загрузить проверку. Попробуйте ещё раз.",
        ]
    } else {
        [
            "en",
            "Browser verification",
            "Please wait while we check your browser and open the profile.",
            "Verification did not finish. Please try again.",
            "This check requires JavaScript.",
            "Retry verification",
            "Back to home",
            "The check could not load. Please try again.",
        ]
    };
    let target_encoded = return_link(target);
    let replacements = [
        ("LANG", text[0]),
        ("TITLE", text[1]),
        (
            "MESSAGE",
            if status == StatusCode::OK {
                text[2]
            } else {
                text[3]
            },
        ),
        ("CHALLENGE", CHALLENGE),
        ("TARGET", &escape(target)),
        ("SITE_KEY", &escape(&app.settings.site_key)),
        ("ACTION", ACTION),
        ("NOSCRIPT", text[4]),
        (
            "RETURN",
            target_encoded.split_once('=').unwrap_or_default().1,
        ),
        ("RETRY", text[5]),
        ("HOME", text[6]),
        ("NONCE", &nonce),
        (
            "UNAVAILABLE",
            &serde_json::to_string(text[7]).unwrap_or_default(),
        ),
        ("PROVIDER", PROVIDER),
    ];
    // One pass over the trusted template: user text is never interpreted as a replacement key.
    let mut body = String::new();
    let mut rest = TEMPLATE;
    while let Some((prefix, remaining)) = rest.split_once("{{") {
        body.push_str(prefix);
        let Some((tag, next)) = remaining.split_once("}}") else {
            return StatusCode::SERVICE_UNAVAILABLE.into_response();
        };
        let Some((_, value)) = replacements.iter().find(|(k, _)| *k == tag) else {
            return StatusCode::SERVICE_UNAVAILABLE.into_response();
        };
        body.push_str(value);
        rest = next;
    }
    body.push_str(rest);
    let csp = format!(
        "default-src 'none'; script-src 'nonce-{nonce}' {PROVIDER}; frame-src {PROVIDER}; connect-src {PROVIDER}; style-src 'unsafe-inline'; form-action 'self'; base-uri 'none'; frame-ancestors 'none'"
    );
    let mut response = (
        status,
        [
            ("content-type", "text/html; charset=utf-8"),
            ("referrer-policy", "strict-origin"),
            ("x-content-type-options", "nosniff"),
            ("content-security-policy", &csp),
        ],
        body,
    )
        .into_response();
    if status == StatusCode::TOO_MANY_REQUESTS {
        response
            .headers_mut()
            .insert("retry-after", HeaderValue::from_static("10"));
    }
    response
}

#[derive(Deserialize)]
struct Verification {
    success: bool,
    hostname: Option<String>,
    action: Option<String>,
}

async fn verify(app: &App, token: &str) -> Option<Verification> {
    let body = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("secret", &app.verify_secret)
        .append_pair("response", token)
        .finish();
    let mut response = app
        .verify_client
        .post(app.verify_url.clone())
        .header("content-type", "application/x-www-form-urlencoded")
        .body(body)
        .send()
        .await
        .ok()?;
    if !response.status().is_success() {
        return None;
    }
    let mut out = Vec::new();
    while let Some(chunk) = response.chunk().await.ok()? {
        if out.len() + chunk.len() > 16_384 {
            return None;
        }
        out.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&out).ok()
}

async fn admit(
    app: &App,
    headers: &HeaderMap,
    host: &str,
    ip: IpAddr,
    source_ip: &str,
) -> Response {
    let Some(uri) = header(headers, "x-forwarded-uri") else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let Some((url, _)) = validated_target(uri) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let api = url.path() == "/api/player/profile";
    let target = if api {
        None
    } else {
        let Some(target) = profile_path(uri) else {
            return StatusCode::BAD_REQUEST.into_response();
        };
        Some(target)
    };
    let now = Instant::now();
    {
        let Ok(mut state) = app.limits.lock() else {
            return StatusCode::SERVICE_UNAVAILABLE.into_response();
        };
        if !state.clients.take(ip, now, 3.0, 20.0) {
            return limited();
        }
        state.checks = state.checks.wrapping_add(1);
        if state.checks.is_multiple_of(1024) {
            state.clients.sweep(now);
            state.verification.sweep(now);
        }
        if api {
            if state.api.active(now) {
                return limited();
            }
            state.api.register(now, 100);
            return StatusCode::NO_CONTENT.into_response();
        }
        if !app.settings.hosts.contains(host) {
            return StatusCode::NO_CONTENT.into_response();
        }
        state.page.register(now, 50);
        if !state.page.active(now) || pass(&app.settings.signing, headers, host, source_ip) {
            return StatusCode::NO_CONTENT.into_response();
        }
        // Do not return widget HTML to navigation clients if repeated
        // headers include the framework's RSC marker.
        if headers.get_all("rsc").iter().any(|value| value == "1") {
            return limited();
        }
    }
    if app
        .bot
        .verified(ip, header(headers, "user-agent").unwrap_or(""))
        .await
    {
        return StatusCode::NO_CONTENT.into_response();
    }
    redirect(StatusCode::FOUND, &return_link(&target.unwrap_or_default()))
}

async fn serve_request(State(app): State<Arc<App>>, request: Request) -> Response {
    let mut response = handle(&app, request).await;
    response.headers_mut().insert(
        "cache-control",
        HeaderValue::from_static("private, no-store"),
    );
    response
}

async fn handle(app: &App, request: Request) -> Response {
    let raw = request.uri().path_and_query().map_or("", |v| v.as_str());
    let method = request.method();
    if raw == "/__health" && method == Method::GET {
        return ([("content-type", "text/plain")], "ok").into_response();
    }
    let headers = request.headers();
    let Some(host) = header(headers, "host").filter(|h| HOSTS.contains(h)) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let Some(source_ip) = header(headers, "x-profile-client-ip") else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let Ok(ip) = source_ip.parse::<IpAddr>() else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if !app.settings.authenticated_proxy(headers) {
        return StatusCode::NOT_FOUND.into_response();
    }
    if request.uri().authority().is_some()
        || !raw.starts_with('/')
        || raw.starts_with("//")
        || raw.contains('\\')
    {
        return StatusCode::BAD_REQUEST.into_response();
    }
    if request.uri().path() == "/internal/profile-admission" && method == Method::GET {
        return admit(app, headers, host, ip, source_ip).await;
    }
    if request.uri().path() != CHALLENGE {
        return StatusCode::NOT_FOUND.into_response();
    }
    if method == Method::GET {
        let value = url::form_urlencoded::parse(request.uri().query().unwrap_or("").as_bytes())
            .find(|(k, _)| k == "return");
        let Some(target) = value.and_then(|(_, value)| profile_path(&value)) else {
            return StatusCode::BAD_REQUEST.into_response();
        };
        if pass(&app.settings.signing, headers, host, source_ip) {
            return redirect(StatusCode::SEE_OTHER, &target);
        }
        return challenge(app, headers, &target, StatusCode::OK);
    }
    if method != Method::POST {
        return (StatusCode::METHOD_NOT_ALLOWED, [("allow", "GET, POST")]).into_response();
    }
    let origin = format!("https://{host}");
    if !app.settings.hosts.contains(host)
        || header(headers, "origin") != Some(&origin)
        || !header(headers, "content-type").is_some_and(|v| {
            v.split_once(';')
                .map_or(v, |(mime, _)| mime.trim_end())
                .eq_ignore_ascii_case("application/x-www-form-urlencoded")
        })
    {
        return StatusCode::FORBIDDEN.into_response();
    }
    let (parts, body) = request.into_parts();
    let headers = &parts.headers;
    let host = header(headers, "host").unwrap_or("");
    let source_ip = header(headers, "x-profile-client-ip").unwrap_or("");
    let body = match tokio::time::timeout(Duration::from_secs(4), to_bytes(body, 8192)).await {
        Ok(Ok(value)) => value,
        Ok(Err(_)) => return StatusCode::PAYLOAD_TOO_LARGE.into_response(),
        Err(_) => return StatusCode::REQUEST_TIMEOUT.into_response(),
    };
    let params = || url::form_urlencoded::parse(&body);
    let Some(target) = params()
        .find(|(k, _)| k == "return")
        .and_then(|(_, v)| profile_path(&v))
    else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let Some((_, token)) = params()
        .find(|(k, _)| k == "token")
        .filter(|(_, v)| !v.is_empty() && v.len() <= 2048)
    else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    if pass(&app.settings.signing, headers, host, source_ip) {
        return redirect(StatusCode::SEE_OTHER, &target);
    }
    let permit_client = app
        .limits
        .lock()
        .is_ok_and(|mut state| state.verification.take(ip, Instant::now(), 0.5, 5.0));
    if !permit_client {
        return challenge(app, headers, &target, StatusCode::TOO_MANY_REQUESTS);
    }
    let Ok(_slot) = app.slots.try_acquire() else {
        return challenge(app, headers, &target, StatusCode::TOO_MANY_REQUESTS);
    };
    let Some(result) = verify(app, &token).await else {
        return challenge(app, headers, &target, StatusCode::SERVICE_UNAVAILABLE);
    };
    if !result.success
        || result.hostname.as_deref() != Some(host)
        || result.action.as_deref() != Some(ACTION)
    {
        return challenge(app, headers, &target, StatusCode::FORBIDDEN);
    }
    let mut response = redirect(StatusCode::SEE_OTHER, &target);
    if let Ok(cookie) =
        HeaderValue::from_str(&signed_cookie(&app.settings.signing, host, source_ip))
    {
        response.headers_mut().insert("set-cookie", cookie);
    }
    response
}

fn app(settings: Settings, verify_secret: String, verify_url: Url) -> io::Result<Arc<App>> {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let verify_client = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_millis(3500))
        .build()
        .map_err(|_| config_error())?;
    Ok(Arc::new(App {
        settings,
        limits: Mutex::default(),
        slots: Semaphore::new(4),
        bot: dns::Verifier::new(),
        verify_client,
        verify_url,
        verify_secret,
    }))
}

async fn listen(
    listener: TcpListener,
    app: Arc<App>,
    shutdown: impl Future<Output = ()>,
) -> io::Result<()> {
    use hyper::{server::conn::http1, service::service_fn};
    use hyper_util::rt::{TokioIo, TokioTimer};
    let capacity = Arc::new(Semaphore::new(64));
    let mut workers = tokio::task::JoinSet::new();
    tokio::pin!(shutdown);
    loop {
        tokio::select! {
            _ = &mut shutdown => break,
            Some(_) = workers.join_next() => {},
            accepted = listener.accept() => {
                let (stream, _) = accepted?;
                let Ok(permit) = capacity.clone().try_acquire_owned() else { continue; };
                let app = app.clone();
                workers.spawn(async move {
                    let _permit=permit;
                    let svc=service_fn(move |request| {
                        let app = app.clone();
                        async move {
                            Ok::<_,std::convert::Infallible>(serve_request(State(app),request.map(Body::new)).await)
                        }
                    });
                    let mut builder=http1::Builder::new();
                    builder.timer(TokioTimer::new()).header_read_timeout(Duration::from_secs(4))
                        .max_buf_size(16384).keep_alive(true);
                    // Bound connection lifetime as well as request header/body work.
                    let _=tokio::time::timeout(Duration::from_secs(20),builder.serve_connection(TokioIo::new(stream),svc)).await;
                });
            }
        }
    }
    workers.shutdown().await;
    Ok(())
}

pub(super) fn run() -> io::Result<()> {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        // Four bot lookups must not monopolize the resolver pool used by siteverify.
        .max_blocking_threads(8)
        .enable_all()
        .build()?;
    let result = runtime.block_on(run_async());
    // libc DNS calls cannot be interrupted. Don't make process shutdown depend
    // on those abandoned, side-effect-free resolver tasks.
    runtime.shutdown_timeout(Duration::from_secs(2));
    result
}

async fn run_async() -> io::Result<()> {
    let settings = Settings::load()?;
    let listener = TcpListener::bind(settings.bind).await?;
    let address = listener.local_addr()?;
    let app = app(
        settings,
        provider_key("TURNSTILE_SECRET_KEY", 120)?,
        Url::parse("https://challenges.cloudflare.com/turnstile/v0/siteverify")
            .map_err(|_| config_error())?,
    )?;
    crate::log_json(
        &serde_json::json!({"event":"profile_admission_ready","address":address.to_string()}),
    );
    listen(listener, app, crate::shutdown_signal()).await
}

#[cfg(test)]
mod tests;
