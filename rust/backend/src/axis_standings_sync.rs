use crate::config;
use rusqlite::{Connection, OpenFlags, OptionalExtension, params};
use serde_json::{Value, json};
use std::{
    collections::HashSet,
    env, fmt,
    path::{Path, PathBuf},
    time::Duration,
};
use url::Url;

pub(crate) const SERVER: &str = "1343726035136413716";
pub(crate) const CHANNEL: &str = "1343726040421367842";
pub(crate) const REFRESH_MS: i64 = 5 * 60_000;
const PAGE_LIMIT: u64 = 20;
const PAGE_BYTES: usize = 4 * 1024 * 1024;
const PAGE_SIZE: &str = "500";
const BUDGET: Duration = Duration::from_secs(12);

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
#[derive(Debug)]
struct FeedError {
    message: &'static str,
    retry: bool,
}
impl fmt::Display for FeedError {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.write_str(self.message)
    }
}
impl std::error::Error for FeedError {}
fn invalid(message: &'static str) -> FeedError {
    FeedError {
        message,
        retry: false,
    }
}
fn transient(message: &'static str) -> FeedError {
    FeedError {
        message,
        retry: true,
    }
}

fn open(path: &Path) -> rusqlite::Result<Connection> {
    let db = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    db.busy_timeout(Duration::from_millis(150))?;
    Ok(db)
}

pub(crate) fn avatar(input: &Value) -> Option<String> {
    let mut url = Url::parse(input.as_str()?).ok()?;
    if url.scheme() != "https"
        || url.port().is_some()
        || !url.username().is_empty()
        || url.password().is_some()
        || !matches!(
            url.host_str(),
            Some("cdn.discordapp.com" | "media.discordapp.net")
        )
    {
        return None;
    }
    let parts: Vec<_> = url.path().strip_prefix('/')?.split('/').collect();
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|c| c.is_ascii_digit());
    let valid = match parts.as_slice() {
        ["avatars", identity, file] => {
            identity.len() <= 20
                && digits(identity)
                && file.rsplit_once('.').is_some_and(|(stem, ext)| {
                    !stem.is_empty()
                        && stem
                            .bytes()
                            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
                        && matches!(ext, "png" | "webp" | "gif" | "jpeg" | "jpg")
                })
        }
        ["embed", "avatars", file] => file.strip_suffix(".png").is_some_and(digits),
        _ => false,
    };
    if !valid {
        return None;
    }
    url.set_fragment(None);
    url.set_query(Some("size=128"));
    Some(url.to_string())
}
fn int(value: &Value, min: i64) -> Option<i64> {
    value
        .as_f64()
        .filter(|value| {
            value.fract() == 0.0 && *value >= min as f64 && value.abs() <= 9_007_199_254_740_991.0
        })
        .map(|value| value as i64)
}
fn number(value: &Value) -> Option<f64> {
    value.as_f64().filter(|n| n.is_finite())
}
fn player(row: &Value) -> Option<Value> {
    let id = row["id"]
        .as_str()
        .filter(|v| (1..=20).contains(&v.len()) && v.bytes().all(|byte| byte.is_ascii_digit()))?;
    let name = row["name"]
        .as_str()
        .filter(|v| !config::trim(v).is_empty() && v.encode_utf16().count() <= 200)?;
    let stats = &row["stats"];
    let peak_mmr = if stats["peak_mmr"].is_null() {
        None
    } else {
        Some(number(&stats["peak_mmr"])?)
    };
    let peak_streak = if stats["peak_streak"].is_null() {
        None
    } else {
        Some(int(&stats["peak_streak"], 0)?)
    };
    Some(json!({
        "id":id, "name":name, "avatarUrl":avatar(&row["avatar_url"]),
        "position":int(&stats["current_rank"],1)?, "mmr":number(&stats["mmr"])?, "peakMmr":peak_mmr,
        "games":int(&stats["totalgames"],0)?, "wins":int(&stats["wins"],0)?,
        "losses":int(&stats["losses"],0)?, "winrate":number(&stats["winrate"]).filter(|n|(0.0..=1.0).contains(n))?,
        "streak":int(&stats["streak"],i64::MIN)?, "peakStreak":peak_streak, "profile":null,
    }))
}
fn deadline(start: tokio::time::Instant) -> std::result::Result<Duration, FeedError> {
    BUDGET
        .checked_sub(start.elapsed())
        .filter(|time| !time.is_zero())
        .ok_or_else(|| transient("AXIS standings download timed out"))
}
async fn fetch(client: &reqwest::Client, base: &Url) -> std::result::Result<Vec<Value>, FeedError> {
    let start = tokio::time::Instant::now();
    let mut combined = Vec::new();
    let mut ids = HashSet::new();
    let mut expected = None;
    for page in 1..=PAGE_LIMIT {
        let mut url = base.clone();
        url.query_pairs_mut().clear().extend_pairs([
            ("display", "players"),
            ("month", "alltime"),
            ("page", &page.to_string()),
            ("page_size", PAGE_SIZE),
        ]);
        let mut response = client
            .get(url)
            .header("accept", "application/json")
            .timeout(deadline(start)?)
            .send()
            .await
            .map_err(|_| transient("AXIS standings network request failed"))?;
        if !response.status().is_success() {
            return Err(invalid("AXIS standings upstream returned HTTP error"));
        }
        if response
            .content_length()
            .is_some_and(|n| n > PAGE_BYTES as u64)
        {
            return Err(invalid("AXIS standings page exceeds 4 MiB"));
        }
        let mut bytes = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|_| transient("AXIS standings download interrupted"))?
        {
            deadline(start)?;
            if bytes.len().saturating_add(chunk.len()) > PAGE_BYTES {
                return Err(invalid("AXIS standings page exceeds 4 MiB"));
            }
            bytes.extend_from_slice(&chunk);
        }
        let value: Value =
            serde_json::from_slice(bytes.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(&bytes))
                .map_err(|_| invalid("invalid AXIS standings JSON"))?;
        if value["server_id"] != SERVER
            || value["channel_id"] != CHANNEL
            || value["display"] != "players"
        {
            return Err(invalid("unexpected AXIS standings source"));
        }
        let [month] = value["months"]
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or_default()
        else {
            return Err(invalid("invalid AXIS standings periods"));
        };
        let Some(rows) = month["data"]
            .as_array()
            .filter(|rows| rows.len() <= 500 && month["month"] == "alltime")
        else {
            return Err(invalid("invalid AXIS standings period"));
        };
        let pager = &month["pagination"];
        let total = int(&pager["total_items"], 0)
            .filter(|n| *n <= 10_000)
            .ok_or_else(|| invalid("invalid AXIS standings item count"))?
            as usize;
        let pages = int(&pager["total_pages"], 0)
            .filter(|n| *n <= PAGE_LIMIT as i64)
            .ok_or_else(|| invalid("invalid AXIS standings page count"))?
            .max(1) as u64;
        if expected
            .replace((total, pages))
            .is_some_and(|prev| prev != (total, pages))
        {
            return Err(invalid("AXIS standings changed during pagination"));
        }
        for row in rows {
            deadline(start)?;
            let player = player(row).ok_or_else(|| invalid("invalid AXIS standings player"))?;
            let id = player["id"]
                .as_str()
                .ok_or_else(|| invalid("AXIS standings player has no ID"))?;
            if !ids.insert(id.to_owned()) {
                return Err(invalid("duplicate AXIS standings player"));
            }
            combined.push(player);
        }
        if page == pages {
            if combined.len() != total {
                return Err(invalid("incomplete AXIS standings"));
            }
            return Ok(combined);
        }
    }
    Err(invalid("too many AXIS standings pages"))
}

#[tokio::main(flavor = "current_thread")]
pub async fn run(args: &[String]) -> Result<Value> {
    run_inner(args).await
}
pub(crate) async fn run_inner(args: &[String]) -> Result<Value> {
    let mut source = Url::parse(&format!(
        "https://api.neatqueue.com/api/v2/leaderboard/{SERVER}/{CHANNEL}"
    ))?;
    let mut flags = args.iter();
    let mut dry = false;
    let mut fixture = false;
    while let Some(flag) = flags.next() {
        match flag.as_str() {
            "--dry-run" => dry = true,
            "--url" if !fixture => {
                let url = Url::parse(flags.next().ok_or("--url requires a loopback fixture")?)?;
                if url.scheme() != "http"
                    || url.host_str() != Some("127.0.0.1")
                    || url.port().is_none()
                    || url.fragment().is_some()
                    || !url.username().is_empty()
                    || url.password().is_some()
                {
                    return Err("--url is restricted to loopback fixtures".into());
                }
                source = url;
                fixture = true;
            }
            _ => return Err("unknown AXIS standings option".into()),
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
        .redirect(reqwest::redirect::Policy::none())
        .build()?;
    let attempt = crate::now_ms();
    if !dry {
        let db = open(&path)?;
        if db
            .query_row("SELECT 1 FROM axis_league_snapshot WHERE id=1", [], |row| {
                row.get::<_, i64>(0)
            })
            .optional()?
            .is_none()
        {
            return Err("AXIS snapshot storage must already be initialized".into());
        }
        if db.execute(
            "UPDATE axis_league_snapshot SET attempted_at=?1 WHERE id=1 AND attempted_at<=?2",
            params![attempt, attempt - REFRESH_MS],
        )? == 0
        {
            return Ok(json!({"unchanged":true}));
        }
    }
    let mut retries = 0;
    let players = loop {
        match fetch(&client, &source).await {
            Err(error) if error.retry && retries < 3 => retries += 1,
            result => break result,
        }
    };
    let players = match players {
        Ok(players) => players,
        Err(error) => {
            if !dry {
                open(&path)?.execute(
                    "UPDATE axis_league_snapshot SET last_error=1 WHERE id=1 AND attempted_at=?1",
                    [attempt],
                )?;
            }
            return Err(error.into());
        }
    };
    if !dry && open(&path)?.execute(
        "UPDATE axis_league_snapshot SET payload=?1,updated_at=?2,last_error=0 WHERE id=1 AND attempted_at=?3",
        params![serde_json::to_string(&players)?,crate::now_ms(),attempt],
    )? != 1
    {
        return Err("AXIS standings refresh lost its publication lease".into());
    }
    Ok(json!({"players":players.len(),"dryRun":dry,"retries":retries}))
}
