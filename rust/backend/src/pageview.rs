use crate::{arena::Limiter, config, http};
use axum::{
    Json, Router,
    body::to_bytes,
    extract::{Request, State},
    http::{HeaderMap, HeaderValue, StatusCode},
    response::{IntoResponse, Response},
    routing::{any, post},
};
use rusqlite::{Connection, OpenFlags, params};
use serde::Deserialize;
use std::{
    env,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::{mpsc, oneshot};
use url::Url;

const BODY_LIMIT: usize = 8192;
const WAIT_BUDGET: Duration = Duration::from_millis(200);
const BOTS: &[&str] = &[
    "bot",
    "crawl",
    "spider",
    "slurp",
    "mediapartners",
    "baidu",
    "sogou",
    "ia_archiver",
    "semrush",
    "ahrefs",
    "mj12",
    "petal",
    "facebookexternalhit",
    "embedly",
    "whatsapp",
    "google-inspection",
    "lighthouse",
    "headless",
    "phantom",
    "puppeteer",
    "playwright",
    "selenium",
    "httpclient",
    "curl",
    "wget",
    "python-requests",
    "go-http-client",
];

#[derive(Deserialize)]
struct Input {
    path: String,
    visitor: String,
    referrer: Option<serde_json::Value>,
}

struct Hit {
    at: i64,
    host: &'static str,
    path: String,
    visitor: String,
    referrer: Option<String>,
}

struct Intake {
    trusted: String,
    rate: Mutex<Limiter>,
    pending: mpsc::Sender<(Hit, oneshot::Sender<()>)>,
}
impl Intake {
    fn new() -> Arc<Self> {
        let path = env::var_os("ADMIN_ANALYTICS_SQLITE_PATH")
            .filter(|p| !p.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("/data/admin-analytics.db"));
        let (send, mut receive) = mpsc::channel::<(Hit, oneshot::Sender<()>)>(64);
        std::thread::spawn(move || {
            let mut connection = None;
            while let Some((hit, ack)) = receive.blocking_recv() {
                if ack.is_closed() {
                    continue;
                }
                // A DB not mounted or migrated yet is retried on the next hit.
                if connection.is_none() {
                    connection = open(&path).ok();
                }
                if let Some(db) = &connection
                    && persist(db, hit).is_err()
                {
                    connection = None;
                }
                let _ = ack.send(());
            }
        });
        Arc::new(Self {
            trusted: config::trusted_ip_header(env::var("TRUSTED_IP_HEADER").ok().as_deref()),
            rate: Mutex::default(),
            pending: send,
        })
    }
}

fn open(path: &Path) -> rusqlite::Result<Connection> {
    let db = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    db.busy_timeout(Duration::from_millis(100))?;
    // Require the current writer schema: the POST and its first-seen trigger
    // must publish atomically. This route never owns migrations or retention.
    let ready: i64 = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM analytics_meta WHERE key='audience_first_time_v1')
          AND EXISTS(SELECT 1 FROM sqlite_schema WHERE type='trigger' AND name='track_first_visit_day' AND tbl_name='page_views')",
        [], |row| row.get(0),
    )?;
    if ready == 0 {
        return Err(rusqlite::Error::InvalidQuery);
    }
    Ok(db)
}

fn persist(db: &Connection, hit: Hit) -> rusqlite::Result<()> {
    db.execute(
        "INSERT INTO page_views (occurred_at, host, path, visitor_id, referrer_host) VALUES (?1,?2,?3,?4,?5)",
        params![hit.at, hit.host, hit.path, hit.visitor, hit.referrer],
    )?;
    Ok(())
}

fn header<'a>(headers: &'a HeaderMap, key: &str) -> Option<&'a str> {
    headers.get(key)?.to_str().ok()
}
fn site(raw: &str) -> Option<&'static str> {
    let mut name = config::trim(raw.split(',').next()?).to_ascii_lowercase();
    if let Some((host, port)) = name.rsplit_once(':')
        && !port.is_empty()
        && port.bytes().all(|c| c.is_ascii_digit())
    {
        name.truncate(host.len());
    }
    match name.strip_prefix("www.").unwrap_or(&name) {
        "tarkovstats.ru" => Some("tarkovstats.ru"),
        "tarkovstats.online" => Some("tarkovstats.online"),
        _ => None,
    }
}
fn admit(headers: &HeaderMap) -> Option<&'static str> {
    if header(headers, "dnt") == Some("1")
        || header(headers, "user-agent").is_some_and(|agent| {
            let agent = agent.to_ascii_lowercase();
            BOTS.iter().any(|needle| agent.contains(needle))
        })
    {
        return None;
    }
    site(header(headers, "x-forwarded-host").or_else(|| header(headers, "host"))?)
}
fn referrer(value: &serde_json::Value) -> Option<String> {
    let value = config::trim(value.as_str()?).to_lowercase();
    let value = value.strip_suffix('.').unwrap_or(&value);
    if value.is_empty() || value.encode_utf16().count() > 253 || value.contains(' ') {
        return None;
    }
    let host = if value.contains("://") {
        let url = Url::parse(value).ok()?;
        let host = url.host_str()?;
        host.strip_suffix('.').unwrap_or(host).to_owned()
    } else {
        value.to_owned()
    };
    (host.len() <= 253
        && site(&host).is_none()
        && host.split('.').all(|part| {
            (1..=63).contains(&part.len())
                && part.as_bytes()[0].is_ascii_alphanumeric()
                && part.as_bytes()[part.len() - 1].is_ascii_alphanumeric()
                && part.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-')
        }))
    .then_some(host)
}
fn parse(bytes: &[u8], host: &'static str, at: i64) -> Option<Hit> {
    let text = String::from_utf8_lossy(bytes.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(bytes));
    let input: Input = serde_json::from_str(&text).ok()?;
    if !(8..=64).contains(&input.visitor.len())
        || !input
            .visitor
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        || !input.path.starts_with('/')
        || input.path.encode_utf16().count() > 500
    {
        return None;
    }
    let path = input.path.split(['?', '#']).next()?;
    let mut last_slash = false;
    let path: String = path
        .chars()
        .filter(|ch| {
            let slash = *ch == '/';
            let keep = !slash || !last_slash;
            last_slash = slash;
            keep
        })
        .collect();
    if path == "/admin" || path.starts_with("/admin/") {
        return None;
    }
    let path = if path == "/player" || path.starts_with("/player/") {
        "/player/:account".to_owned()
    } else {
        path
    };
    Some(Hit {
        at,
        host,
        path,
        visitor: input.visitor,
        referrer: input.referrer.as_ref().and_then(referrer),
    })
}
fn response(body: impl IntoResponse) -> Response {
    let mut response = body.into_response();
    response
        .headers_mut()
        .insert("cache-control", HeaderValue::from_static("no-store"));
    response
        .headers_mut()
        .insert("x-robots-tag", HeaderValue::from_static("noindex"));
    response
}
async fn options() -> Response {
    let mut out = StatusCode::NO_CONTENT.into_response();
    out.headers_mut()
        .insert("allow", HeaderValue::from_static("OPTIONS, POST"));
    out
}
async fn receive(State(state): State<Arc<Intake>>, request: Request) -> Response {
    let at = crate::now_ms();
    let ip = header(request.headers(), &state.trusted)
        .map(config::trim)
        .filter(|value| !value.is_empty() && value.len() <= 128)
        .unwrap_or("unknown");
    if !state.rate.lock().unwrap().allow_max(ip, at, 60) {
        return response((
            StatusCode::TOO_MANY_REQUESTS,
            Json(serde_json::json!({"error":"rate_limited"})),
        ));
    }
    if let Some(host) = admit(request.headers())
        && let Ok(Ok(bytes)) = tokio::time::timeout(
            Duration::from_secs(2),
            to_bytes(request.into_body(), BODY_LIMIT),
        )
        .await
        && let Some(hit) = parse(&bytes, host, at)
    {
        let (send, ack) = oneshot::channel();
        if state.pending.try_send((hit, send)).is_ok() {
            let _ = tokio::time::timeout(WAIT_BUDGET, ack).await;
        }
    }
    response(StatusCode::NO_CONTENT)
}

pub fn router() -> Router {
    Router::new()
        .route(
            "/api/pageview",
            post(receive)
                .options(options)
                .fallback(http::method_not_allowed),
        )
        .route("/api/pageview/", any(http::trailing))
        .with_state(Intake::new())
}
