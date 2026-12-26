//! First-party, anonymous browser telemetry (not pageview or request analytics).
use crate::{arena::Limiter, config, http};
use axum::{
    Json, Router,
    body::to_bytes,
    extract::{Request, State},
    http::{HeaderMap, HeaderValue, StatusCode},
    response::{IntoResponse, Response},
    routing::{any, post},
};
use rusqlite::{Connection, Transaction, TransactionBehavior, config::DbConfig, params};
use serde_json::{Value, json};
use std::{
    env,
    path::PathBuf,
    sync::{Arc, Mutex, mpsc},
    thread,
    time::Duration,
};
use tokio::sync::oneshot;

const BOT_WORDS: &str = "bot crawl spider slurp mediapartners baidu sogou exabot facebot ia_archiver semrush ahrefs mj12 dotbot petal bytespider gptbot claudebot ccbot perplexity facebookexternalhit twitterbot linkedinbot embedly slackbot telegrambot discordbot whatsapp google-inspection adsbot lighthouse headless phantom puppeteer playwright selenium httpclient curl wget python-requests go-http-client";
const METRICS: &[&str] = &[
    "ttfb",
    "dns",
    "connect",
    "tls",
    "download",
    "dom_interactive",
    "load",
    "client_ready",
    "fcp",
    "lcp",
    "long_task",
    "api_total",
    "api_ttfb",
    "api_download",
    "api_server",
];
const ENDPOINTS: &[&str] = &[
    "profile",
    "search",
    "risk",
    "cohort",
    "average",
    "baseline",
    "progression",
    "leaderboard",
    "comparison",
];
const MODES: &[&str] = &["regular", "pve", "arena", "pvp-season"];
const HOUR: i64 = 3_600_000;

struct Sample {
    endpoint: Option<&'static str>,
    metric: &'static str,
    value: f64,
}
struct Batch {
    at: i64,
    host: &'static str,
    path: String,
    samples: Vec<Sample>,
}
type Job = (Batch, oneshot::Sender<()>);
struct Beacon {
    trusted: String,
    limiter: Mutex<Limiter>,
    queue: mpsc::SyncSender<Job>,
}
impl Beacon {
    fn start() -> Self {
        let path = env::var_os("ADMIN_ANALYTICS_SQLITE_PATH")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("/data/admin-analytics.db"));
        let allow_wal = env::var("BROWSER_PERFORMANCE_ALLOW_WAL").as_deref() == Ok("1");
        let (queue, rx) = mpsc::sync_channel::<Job>(64);
        thread::Builder::new()
            .name("browser-performance".into())
            .spawn(move || {
                let (mut db, mut next_prune, mut retry) = (None, 0, 0);
                for (batch, done) in rx {
                    if batch.at >= retry {
                        if db.as_ref().is_some_and(connection_moved) {
                            db = None;
                            next_prune = 0;
                        }
                        if db.is_none() {
                            db = open(&path, allow_wal).ok();
                        }
                        if let Some(conn) = db.as_mut() {
                            if record(conn, &batch, allow_wal).is_ok() {
                                if batch.at >= next_prune {
                                    let trim = prune(conn, batch.at, allow_wal);
                                    next_prune = batch.at
                                        + match trim {
                                            Ok(n) if n < 5000 => HOUR,
                                            _ => 5_000,
                                        };
                                }
                            } else {
                                db = None;
                                retry = batch.at + 1_000;
                            }
                        } else {
                            retry = batch.at + 1_000;
                        }
                    }
                    let _ = done.send(());
                }
            })
            .expect("browser performance writer thread");
        Self {
            trusted: config::trusted_ip_header(env::var("TRUSTED_IP_HEADER").ok().as_deref()),
            limiter: Mutex::default(),
            queue,
        }
    }
}
#[cfg(unix)]
fn connection_moved(db: &Connection) -> bool {
    let mut moved = 1;
    db.file_control(
        rusqlite::DEFAULT_NAME,
        rusqlite::FileControl::HasMoved(&mut moved),
    )
    .is_err()
        || moved != 0
}
#[cfg(not(unix))]
fn connection_moved(_: &Connection) -> bool {
    true
}

fn require_journal(db: &Connection, allow_wal: bool) -> rusqlite::Result<()> {
    // This writer touches one live database. Keep detached copies protected
    // by default and leave the attached moderation transaction unchanged.
    let journal: String = db.pragma_query_value(None, "journal_mode", |row| row.get(0))?;
    if !(journal.eq_ignore_ascii_case("delete") || allow_wal && journal.eq_ignore_ascii_case("wal"))
    {
        return Err(rusqlite::Error::InvalidQuery);
    }
    Ok(())
}

fn write_transaction(db: &mut Connection, allow_wal: bool) -> rusqlite::Result<Transaction<'_>> {
    // Acquiring the writer lock refreshes the pager before checking, and keeps
    // another connection from switching modes between the check and the write.
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    require_journal(&tx, allow_wal)?;
    Ok(tx)
}

fn open(path: &PathBuf, allow_wal: bool) -> rusqlite::Result<Connection> {
    let mut db = Connection::open(path)?;
    // Even rejecting WAL can otherwise checkpoint and unlink it on last close.
    db.set_db_config(DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE, true)?;
    db.busy_timeout(Duration::from_millis(100))?;
    require_journal(&db, allow_wal)?;
    let tx = write_transaction(&mut db, allow_wal)?;
    tx.execute_batch("CREATE TABLE IF NOT EXISTS browser_performance (
       id INTEGER PRIMARY KEY, occurred_at INTEGER NOT NULL, host TEXT NOT NULL, path TEXT NOT NULL,
       endpoint TEXT, metric TEXT NOT NULL, value REAL NOT NULL
      ); CREATE INDEX IF NOT EXISTS idx_browser_performance_time ON browser_performance(occurred_at);")?;
    tx.commit()?;
    Ok(db)
}

fn prune(db: &mut Connection, now: i64, allow_wal: bool) -> rusqlite::Result<usize> {
    let tx = write_transaction(db, allow_wal)?;
    let deleted = tx.execute(
        "DELETE FROM browser_performance WHERE id IN (SELECT id FROM browser_performance WHERE occurred_at<? ORDER BY occurred_at LIMIT 5000)",
        [now - 7 * 24 * HOUR],
    )?;
    tx.commit()?;
    Ok(deleted)
}

fn record(db: &mut Connection, batch: &Batch, allow_wal: bool) -> rusqlite::Result<()> {
    let tx = write_transaction(db, allow_wal)?;
    {
        let mut insert=tx.prepare_cached("INSERT INTO browser_performance(occurred_at,host,path,endpoint,metric,value) VALUES(?,?,?,?,?,?)")?;
        for s in &batch.samples {
            insert.execute(params![
                batch.at,
                batch.host,
                &batch.path,
                s.endpoint,
                s.metric,
                s.value
            ])?;
        }
    }
    tx.commit()
}
fn header<'a>(h: &'a HeaderMap, key: &str) -> Option<&'a str> {
    h.get(key)?.to_str().ok()
}
fn canonical(raw: &str) -> Option<&'static str> {
    let head = config::trim(raw.split(',').next()?).to_ascii_lowercase();
    let host = head
        .rsplit_once(':')
        .filter(|(_, port)| !port.is_empty() && port.bytes().all(|c| c.is_ascii_digit()))
        .map_or(head.as_str(), |(host, _)| host);
    match host.strip_prefix("www.").unwrap_or(host) {
        "tarkovstats.online" => Some("tarkovstats.online"),
        "tarkovstats.ru" => Some("tarkovstats.ru"),
        _ => None,
    }
}
fn admit(h: &HeaderMap) -> Option<&'static str> {
    if header(h, "dnt") == Some("1")
        || header(h, "sec-fetch-site") == Some("cross-site")
        || header(h, "user-agent").is_some_and(|s| {
            let s = s.to_ascii_lowercase();
            BOT_WORDS.split_ascii_whitespace().any(|b| s.contains(b))
        })
    {
        return None;
    }
    let host = canonical(header(h, "x-forwarded-host").or_else(|| header(h, "host"))?)?;
    let origin = match header(h, "origin")? {
        "https://tarkovstats.ru" | "https://www.tarkovstats.ru" => "tarkovstats.ru",
        "https://tarkovstats.online" | "https://www.tarkovstats.online" => "tarkovstats.online",
        _ => return None,
    };
    (host == origin).then_some(host)
}
fn page(raw: &str) -> Option<String> {
    if !raw.starts_with('/') || raw.encode_utf16().count() > 500 {
        return None;
    }
    let parts = raw[1..].split('/').collect::<Vec<_>>();
    match parts.as_slice() {
        ["player", mode, aid] if MODES.contains(mode) && !aid.is_empty() => {
            Some(format!("/player/{mode}/:account"))
        }
        ["player", aid] if !aid.is_empty() => Some("/player/:account".to_owned()),
        ["population" | "average", mode] if MODES.contains(mode) => Some(raw.to_owned()),
        [""] | ["population" | "average" | "leaderboard" | "compare"] => Some(raw.to_owned()),
        _ => None,
    }
}
fn parse(body: &[u8], host: &'static str, at: i64) -> Option<Batch> {
    // Match TextDecoder's replacement semantics and removal of a UTF-8 BOM.
    let text = String::from_utf8_lossy(body.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(body));
    let decoded: Value = serde_json::from_str(&text).ok()?;
    let path = page(decoded["path"].as_str()?)?;
    let rows = decoded["samples"]
        .as_array()
        .filter(|rows| (1..=20).contains(&rows.len()))?;
    let samples = rows
        .iter()
        .map(|row| {
            let metric = *METRICS
                .iter()
                .find(|m| row["metric"].as_str() == Some(**m))?;
            let endpoint = if metric.starts_with("api_") {
                Some(
                    *ENDPOINTS
                        .iter()
                        .find(|e| row["endpoint"].as_str() == Some(**e))?,
                )
            } else {
                if !row["endpoint"].is_null() {
                    return None;
                }
                None
            };
            let duration = row["value"]
                .as_f64()
                .filter(|d| (0.0..=300_000.0).contains(d))?;
            Some(Sample {
                metric,
                endpoint,
                value: (duration * 100.0).round() / 100.0,
            })
        })
        .collect::<Option<Vec<_>>>()?;
    Some(Batch {
        at,
        host,
        path,
        samples,
    })
}
fn respond(mut response: Response) -> Response {
    response
        .headers_mut()
        .insert("cache-control", HeaderValue::from_static("no-store"));
    response
        .headers_mut()
        .insert("x-robots-tag", HeaderValue::from_static("noindex"));
    response
}
async fn receive(State(state): State<Arc<Beacon>>, req: Request) -> Response {
    let empty = || respond(StatusCode::NO_CONTENT.into_response());
    let Some(host) = admit(req.headers()) else {
        return empty();
    };
    let ip = header(req.headers(), &state.trusted)
        .map(config::trim)
        .filter(|v| !v.is_empty() && v.len() <= 128)
        .unwrap_or("unknown");
    let at = crate::now_ms();
    if !state.limiter.lock().unwrap().allow_max(ip, at, 20) {
        return respond(
            (
                StatusCode::TOO_MANY_REQUESTS,
                Json(json!({"error":"rate_limited"})),
            )
                .into_response(),
        );
    }
    if let Ok(Ok(bytes)) =
        tokio::time::timeout(Duration::from_secs(2), to_bytes(req.into_body(), 8192)).await
        && let Some(batch) = parse(&bytes, host, at)
    {
        let (tx, rx) = oneshot::channel();
        if state.queue.try_send((batch, tx)).is_ok() {
            let _ = tokio::time::timeout(Duration::from_millis(200), rx).await;
        }
    }
    empty()
}
pub fn router() -> Router {
    Router::new()
        .route(
            "/api/performance",
            post(receive)
                .options(crate::http::options_post)
                .fallback(http::method_not_allowed),
        )
        .route("/api/performance/", any(http::trailing))
        .with_state(Arc::new(Beacon::start()))
}
