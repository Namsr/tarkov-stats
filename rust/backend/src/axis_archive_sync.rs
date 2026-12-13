use crate::{
    axis_archive_publish::{self, Progress},
    axis_archive_wire::{self, Page},
    axis_standings_sync::{REFRESH_MS, SERVER},
};
use rusqlite::{Connection, OpenFlags, TransactionBehavior, params};
use serde_json::{Value, json};
use std::{
    collections::HashSet,
    env,
    path::{Path, PathBuf},
    time::Duration,
};
use url::Url;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
const LIMIT: usize = 4 * 1024 * 1024;
const BUDGET: Duration = Duration::from_secs(25);
const PER_REQUEST: Duration = Duration::from_secs(12);
const PAGE_SIZE: u64 = 50;
const MAX_KNOWN: usize = 60_000;

fn open(path: &Path, write: bool) -> rusqlite::Result<Connection> {
    let flags = if write {
        OpenFlags::SQLITE_OPEN_READ_WRITE
    } else {
        OpenFlags::SQLITE_OPEN_READ_ONLY
    };
    let db = Connection::open_with_flags(path, flags)?;
    db.busy_timeout(Duration::from_millis(250))?;
    Ok(db)
}
fn acquire(path: &Path, now: i64, dry: bool) -> Result<Option<(Progress, HashSet<u64>)>> {
    let mut db = open(path, !dry)?;
    let tx = db.transaction_with_behavior(if dry {
        TransactionBehavior::Deferred
    } else {
        TransactionBehavior::Immediate
    })?;
    let mut cursor = Progress::read(&tx)?;
    let interval = if cursor.complete { REFRESH_MS } else { 30_000 };
    if !dry && (cursor.attempted > now.saturating_sub(interval)) {
        return Ok(None);
    }
    if cursor.next < 2 {
        return Err("invalid AXIS archive cursor".into());
    }
    if !dry {
        let changed = tx.execute(
            "UPDATE axis_archive_state SET attempted_at=?1 WHERE id=1 AND attempted_at=?2",
            params![now, cursor.attempted],
        )?;
        if changed != 1 {
            return Ok(None);
        }
        cursor.attempted = now;
    }
    let mut saved = HashSet::new();
    {
        let mut stmt = tx.prepare("SELECT number FROM axis_archive_matches")?;
        for row in stmt.query_map([], |r| r.get::<_, i64>(0))? {
            if saved.len() >= MAX_KNOWN {
                return Err("AXIS archive index exceeds size limit".into());
            }
            saved.insert(u64::try_from(row?)?);
        }
    }
    tx.commit()?;
    Ok(Some((cursor, saved)))
}

#[derive(Debug)]
struct Failure {
    why: &'static str,
    retry: bool,
}
impl std::error::Error for Failure {}
impl std::fmt::Display for Failure {
    fn fmt(&self, fmt: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        fmt.write_str(self.why)
    }
}
fn bad(why: &'static str) -> Failure {
    Failure { why, retry: false }
}
fn transient(why: &'static str) -> Failure {
    Failure { why, retry: true }
}
async fn attempt(
    client: &reqwest::Client,
    url: Url,
    no: u64,
    budget: Duration,
) -> std::result::Result<Page, Failure> {
    let mut response = client
        .get(url)
        .header("accept", "application/json")
        .header("cache-control", "no-store")
        .timeout(budget.min(PER_REQUEST))
        .send()
        .await
        .map_err(|_| transient("AXIS history request interrupted"))?;
    if !response.status().is_success() {
        return Err(bad("AXIS history upstream returned HTTP error"));
    }
    if response
        .content_length()
        .is_some_and(|size| size > LIMIT as u64)
    {
        return Err(bad("AXIS history page too large"));
    }
    let mut body = Vec::new();
    while let Some(bytes) = response
        .chunk()
        .await
        .map_err(|_| transient("AXIS history response interrupted"))?
    {
        if bytes.len().saturating_add(body.len()) > LIMIT {
            return Err(bad("AXIS history page too large"));
        }
        body.extend_from_slice(&bytes);
    }
    let value: Value =
        serde_json::from_slice(body.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(&body))
            .map_err(|_| bad("invalid AXIS history JSON"))?;
    axis_archive_wire::parse(&value, no, PAGE_SIZE).map_err(bad)
}
async fn read_page(
    client: &reqwest::Client,
    endpoint: &Url,
    no: u64,
    start: tokio::time::Instant,
) -> std::result::Result<Page, Failure> {
    let mut url = endpoint.clone();
    url.query_pairs_mut().clear().extend_pairs([
        ("page", no.to_string()),
        ("page_size", PAGE_SIZE.to_string()),
        ("order", "desc".into()),
    ]);
    for n in 0..=3 {
        let left = BUDGET
            .checked_sub(start.elapsed())
            .filter(|d| !d.is_zero())
            .ok_or_else(|| bad("AXIS history budget exhausted"))?;
        match attempt(client, url.clone(), no, left).await {
            Err(fail) if fail.retry && n < 3 => (),
            result => return result,
        }
    }
    Err(bad("AXIS history budget exhausted"))
}
async fn download(
    client: &reqwest::Client,
    url: &Url,
    cursor: &mut Progress,
    known: &mut HashSet<u64>,
    out: &mut Vec<Page>,
) -> std::result::Result<(), Failure> {
    let start = tokio::time::Instant::now();
    let was_complete = cursor.complete;
    let head = read_page(client, url, 1, start).await?;
    let max_page = head.pages;
    update(cursor, known, out, head);
    let reconcile = was_complete && cursor.complete;
    for _ in 0..2 {
        if cursor.complete && !reconcile {
            break;
        }
        let page = u64::try_from(cursor.next).map_err(|_| bad("invalid AXIS history cursor"))?;
        if page < 2 || page > max_page {
            break;
        }
        let next = read_page(client, url, page, start).await?;
        update(cursor, known, out, next);
        if page == max_page {
            break;
        }
    }
    Ok(())
}
fn update(cursor: &mut Progress, known: &mut HashSet<u64>, out: &mut Vec<Page>, page: Page) {
    known.extend(page.matches.iter().map(|m| m.number));
    cursor.advance(&page, known.len() as u64);
    out.push(page);
}

#[tokio::main(flavor = "current_thread")]
pub(crate) async fn run(args: &[String]) -> Result<Value> {
    run_inner(args).await
}
pub(crate) async fn run_inner(args: &[String]) -> Result<Value> {
    let mut url = Url::parse(&format!(
        "https://api.neatqueue.com/api/v1/history/{SERVER}"
    ))?;
    let mut args = args.iter();
    let mut fixture = false;
    let mut dry = false;
    while let Some(option) = args.next() {
        match option.as_str() {
            "--dry-run" if !dry => dry = true,
            "--url" if !fixture => {
                let value = Url::parse(args.next().ok_or("missing fixed loopback URL")?)?;
                if value.scheme() != "http"
                    || value.host_str() != Some("127.0.0.1")
                    || value.port().is_none()
                    || value.fragment().is_some()
                    || !value.username().is_empty()
                    || value.password().is_some()
                {
                    return Err("AXIS history --url is restricted to loopback fixtures".into());
                }
                fixture = true;
                url = value;
            }
            _ => return Err("unknown AXIS archive sync option".into()),
        }
    }
    let path = env::var_os("ADMIN_ANALYTICS_SQLITE_PATH")
        .filter(|p| !p.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/data/admin-analytics.db"));
    if rustls::crypto::CryptoProvider::get_default().is_none() {
        let _ = rustls::crypto::ring::default_provider().install_default();
    }
    let client = reqwest::Client::builder()
        .https_only(!fixture)
        .no_proxy()
        .connect_timeout(Duration::from_secs(4))
        .redirect(reqwest::redirect::Policy::none())
        .build()?;
    let now = crate::now_ms();
    let Some((mut cursor, mut known)) = acquire(&path, now, dry)? else {
        return Ok(json!({"state":"skipped"}));
    };
    let lease = cursor.attempted;
    let mut pages = Vec::new();
    let fetched = download(&client, &url, &mut cursor, &mut known, &mut pages).await;
    if dry {
        fetched?;
        return Ok(
            json!({"state":"dry_run","pages":pages.len(),"matches":known.len(),
            "complete":cursor.complete,"nextPage":cursor.next}),
        );
    }
    let mut db = open(&path, true)?;
    if pages.is_empty() {
        let changed = db.execute(
            "UPDATE axis_archive_state SET last_error=1 WHERE id=1 AND attempted_at=?1",
            [lease],
        )?;
        if changed != 1 {
            return Err("AXIS archive refresh lease lost".into());
        }
        fetched?;
        return Err("AXIS archive refresh yielded no pages".into());
    }
    let reason = fetched.as_ref().err().map(|failure| failure.why);
    let mut report = match axis_archive_publish::publish_outcome(
        &mut db,
        lease,
        now,
        &pages,
        reason.is_some(),
    ) {
        Ok(report) => report,
        Err(error) => {
            // An expired task may not mark a newer owner's data stale.
            let _ = db.execute(
                "UPDATE axis_archive_state SET last_error=1 WHERE id=1 AND attempted_at=?1",
                [lease],
            );
            return Err(error);
        }
    };
    report["pages"] = json!(pages.len());
    report["state"] = json!(if reason.is_some() {
        "partial"
    } else {
        "published"
    });
    if let Some(reason) = reason {
        report["reason"] = json!(reason);
    }
    Ok(report)
}
