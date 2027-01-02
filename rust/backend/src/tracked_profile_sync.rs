use crate::{
    snapshot_capture,
    snapshot_normalization::Mode,
    snapshot_upstream::{self, Prepared},
    stored_profile_publication, tarkov_profile_parser, tarkov_xp_reference,
};
use futures_util::future::{BoxFuture, FutureExt, WeakShared};
use rusqlite::{Connection, OpenFlags, params};
use serde::Serialize;
use serde_json::{Value, json, value::RawValue};
use std::{
    collections::HashMap,
    env,
    error::Error,
    ffi::OsStr,
    fs,
    io::Read,
    path::{Path, PathBuf},
    sync::Mutex,
    time::Duration,
};

const MAX_JSON: usize = 8 * 1024 * 1024;
const MAX_SAFE: i64 = 9_007_199_254_740_991;

pub(crate) struct Job {
    pub(crate) progression: PathBuf,
    pub(crate) players: PathBuf,
    pub(crate) mode: Mode,
    pub(crate) aid: i64,
    pub(crate) expected: i64,
}
enum Source {
    Stdin,
    Static { live_levels: bool },
}
#[derive(Clone)]
pub(crate) enum Profile {
    Found(Box<RawValue>),
    Missing,
}

type PendingRead = WeakShared<BoxFuture<'static, Result<Profile, &'static str>>>;

/// Only the two public HTTP readers, after their existing admission limits.
/// The full canonical URL includes the origin and aid. Never retain a body
/// or keep the transport alive after the last waiter leaves.
#[derive(Default)]
pub(crate) struct PublicReads(Mutex<HashMap<String, PendingRead>>);

impl PublicReads {
    pub(crate) async fn fetch(
        &self,
        mode: Mode,
        client: &reqwest::Client,
        url: String,
    ) -> Result<Profile, &'static str> {
        if !matches!(mode, Mode::Regular) {
            return fetch_cached(client, &url).await;
        }
        let pending = {
            let mut reads = self.0.lock().unwrap();
            reads.retain(|_, weak| weak.upgrade().is_some_and(|read| read.peek().is_none()));
            if let Some(read) = reads.get(&url).and_then(WeakShared::upgrade) {
                read
            } else {
                let key = url.clone();
                let client = client.clone();
                let read = async move { fetch_cached(&client, &url).await }
                    .boxed()
                    .shared();
                reads.insert(key, read.downgrade().expect("unpolled read"));
                read
            }
        };
        pending.await
    }
}

#[derive(Serialize)]
struct Payload<'a> {
    profile: &'a RawValue,
    levels: &'a [tarkov_profile_parser::Level],
}
pub(crate) fn url(mode: Mode, aid: i64) -> String {
    let path = match mode {
        Mode::Regular => "profile",
        Mode::Pve => "pve",
    };
    format!("https://players.tarkov.dev/{path}/{aid}.json")
}
/// Match the old forced profile request: the public CDN can cache the
/// canonical object for a day, while the feed version is only a lower bound.
fn fresh_nonce() -> i64 {
    use std::sync::atomic::{AtomicI64, Ordering};
    static LAST: AtomicI64 = AtomicI64::new(0);
    let at = crate::now_ms();
    let next = |previous: i64| at.max(previous.saturating_add(1));
    let before = LAST
        .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |previous| {
            Some(next(previous))
        })
        .expect("an unconditional cache version update succeeds");
    next(before)
}
// Keep the existing diagnostic strings for existing readers. Only temporary
// transport/status failures qualify for the PvE comparison retry window.
#[derive(Clone, Copy, Debug)]
pub(crate) enum ReadError {
    Temporary(&'static str),
    Other(&'static str),
}
impl ReadError {
    fn message(self) -> &'static str {
        match self {
            Self::Temporary(message) | Self::Other(message) => message,
        }
    }
}

pub(crate) async fn fetch(client: &reqwest::Client, source: &str) -> Result<Profile, &'static str> {
    fetch_inner(client, source, true)
        .await
        .map_err(ReadError::message)
}
pub(crate) async fn fetch_cached(
    client: &reqwest::Client,
    source: &str,
) -> Result<Profile, &'static str> {
    fetch_cached_classified(client, source)
        .await
        .map_err(ReadError::message)
}
pub(crate) async fn fetch_cached_classified(
    client: &reqwest::Client,
    source: &str,
) -> Result<Profile, ReadError> {
    fetch_inner(client, source, false).await
}
async fn fetch_inner(
    client: &reqwest::Client,
    source: &str,
    force: bool,
) -> Result<Profile, ReadError> {
    let mut url =
        url::Url::parse(source).map_err(|_| ReadError::Other("invalid public profile source"))?;
    if force {
        url.query_pairs_mut()
            .append_pair("v", &fresh_nonce().to_string());
    }
    let mut request = client
        .get(url)
        .header(reqwest::header::ACCEPT, "application/json")
        .header(reqwest::header::ACCEPT_ENCODING, "gzip");
    if force {
        request = request.header(
            reqwest::header::CACHE_CONTROL,
            "no-cache, no-store, max-age=0",
        );
    }
    if crate::night_ranges::enabled() || crate::night_ranges::untar(source) {
        return body_classified(Ok(crate::night_ranges::download(request, true)
            .await
            .map_err(ReadError::Other)?))
        .await;
    }
    body_classified(request.send().await).await
}
pub(crate) async fn body(
    result: Result<reqwest::Response, reqwest::Error>,
) -> Result<Profile, &'static str> {
    body_classified(result).await.map_err(ReadError::message)
}
async fn body_classified(
    result: Result<reqwest::Response, reqwest::Error>,
) -> Result<Profile, ReadError> {
    let mut response = result.map_err(|_| ReadError::Temporary("public profile request failed"))?;
    let status = response.status();
    if status == reqwest::StatusCode::NOT_FOUND {
        return Ok(Profile::Missing);
    }
    if !status.is_success() {
        let message = "public profile request returned an unsuccessful status";
        return Err(
            if status.is_server_error()
                || status == reqwest::StatusCode::REQUEST_TIMEOUT
                || status == reqwest::StatusCode::TOO_MANY_REQUESTS
            {
                ReadError::Temporary(message)
            } else {
                ReadError::Other(message)
            },
        );
    }
    if response
        .content_length()
        .is_some_and(|size| size > MAX_JSON as u64)
    {
        return Err(ReadError::Other("public profile response is too large"));
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| ReadError::Temporary("public profile response interrupted"))?
    {
        if bytes.len().saturating_add(chunk.len()) > MAX_JSON {
            return Err(ReadError::Other("public profile response is too large"));
        }
        bytes.extend_from_slice(&chunk);
    }
    let bytes = crate::night_ranges::profile_bytes(response.headers(), bytes, MAX_JSON)
        .map_err(ReadError::Other)?;
    let raw = serde_json::from_slice::<Box<RawValue>>(&bytes)
        .map_err(|_| ReadError::Other("public profile returned invalid JSON"))?;
    Ok(Profile::Found(raw))
}
fn mark_dirty(path: &Path, scope: &str, now: i64) -> rusqlite::Result<()> {
    let db = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    db.busy_timeout(Duration::from_millis(250))?;
    db.execute("INSERT INTO average_publication_state(scope,dirty_at) VALUES(?1,?2)
        ON CONFLICT(scope) DO UPDATE SET dirty_at=MAX(COALESCE(average_publication_state.dirty_at,0),excluded.dirty_at)",
        params![scope,now])?;
    Ok(())
}
fn publication_path() -> Option<PathBuf> {
    let enabled = env::var("AVERAGE_PUBLICATIONS_ENABLED").ok();
    let default = env::var("NODE_ENV").as_deref() == Ok("production");
    if enabled.as_deref() == Some("false") || (enabled.as_deref() != Some("true") && !default) {
        return None;
    }
    Some(
        env::var_os("AVERAGE_PUBLICATION_SQLITE_PATH")
            .filter(|p| !p.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("/data/average-publications.db")),
    )
}
pub(crate) fn mark_average_dirty(scope: &str, at: i64) -> bool {
    if let Some(path) = publication_path()
        && let Err(error) = mark_dirty(&path, scope, at)
    {
        eprintln!(
            "average publication dirty marker failed: {:?}",
            error.sqlite_error_code()
        );
        return false;
    }
    true
}
pub(crate) fn sync(job: &Job, source: &[u8]) -> Result<Value, Box<dyn Error>> {
    let mut result = sync_with_receipt(job, source)?;
    if let Some(fields) = result.as_object_mut() {
        fields.remove("capture");
    }
    Ok(result)
}
pub(crate) fn sync_raw(job: &Job, raw: &RawValue) -> Result<Value, Box<dyn Error>> {
    sync_raw_with_levels(job, raw, tarkov_xp_reference::fallback())
}

pub(crate) fn capture_for_web(job: &Job, raw: &RawValue) -> Result<bool, Box<dyn Error>> {
    capture_raw_with_dirty(job, raw, tarkov_xp_reference::fallback())
        .map(|(_, dirty)| dirty)
        .map_err(|(_, error)| error)
}
pub(crate) fn sync_raw_with_levels(
    job: &Job,
    raw: &RawValue,
    levels: &[tarkov_profile_parser::Level],
) -> Result<Value, Box<dyn Error>> {
    capture_raw(job, raw, levels).map_err(|(_, error)| error)
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum CaptureStage {
    Payload,
    Paths,
    History,
    Current,
}

// Keep the original error intact: CLI and HTTP callers downcast SQLite errors.
type CaptureResult = Result<Value, (CaptureStage, Box<dyn Error>)>;

pub(crate) fn capture_raw(
    job: &Job,
    raw: &RawValue,
    levels: &[tarkov_profile_parser::Level],
) -> CaptureResult {
    capture_raw_with_dirty(job, raw, levels).map(|(output, _)| output)
}

pub(crate) fn capture_raw_with_dirty(
    job: &Job,
    raw: &RawValue,
    levels: &[tarkov_profile_parser::Level],
) -> Result<(Value, bool), (CaptureStage, Box<dyn Error>)> {
    let source = serde_json::to_vec(&Payload {
        profile: raw,
        levels,
    })
    .map_err(|e| (CaptureStage::Payload, e.into()))?;
    capture(job, &source)
}
pub(crate) fn sync_with_receipt(job: &Job, source: &[u8]) -> Result<Value, Box<dyn Error>> {
    capture(job, source)
        .map(|(output, _)| output)
        .map_err(|(_, error)| error)
}
fn capture(job: &Job, source: &[u8]) -> Result<(Value, bool), (CaptureStage, Box<dyn Error>)> {
    let candidate = snapshot_upstream::prepare_with_levels(
        source,
        job.aid,
        job.mode,
        job.expected,
        tarkov_xp_reference::fallback(),
    )
    .map_err(|e| (CaptureStage::Payload, e.into()))?;
    let snapshot = match candidate {
        Prepared::Snapshot(snapshot) => snapshot,
        Prepared::Unchanged(output) => return Ok((output, true)),
    };
    let history =
        fs::canonicalize(&job.progression).map_err(|e| (CaptureStage::Paths, e.into()))?;
    let players = fs::canonicalize(&job.players).map_err(|e| (CaptureStage::Paths, e.into()))?;
    if history == players {
        return Err((
            CaptureStage::Paths,
            "history and current players must be separate databases".into(),
        ));
    }
    // Keep the existing history-first ordering. The two files may use WAL:
    // don't pretend both commits are atomic. Retrying is safe after either failure.
    let saved = snapshot_capture::run_input(&history, job.mode, &snapshot)
        .map_err(|e| (CaptureStage::History, e))?;
    let is_new = saved["inserted"] == true;
    let published =
        stored_profile_publication::write(&players, job.mode, &snapshot, snapshot.captured_at);
    let dirty = !is_new || mark_average_dirty(job.mode.as_str(), snapshot.captured_at);
    let published = published.map_err(|e| (CaptureStage::Current, e))?;
    let state = if is_new {
        json!("updated")
    } else {
        saved["status"].clone()
    };
    Ok((
        json!({"state":state,"profileUpdatedAt":snapshot.upstream_updated_at,"playersState":published.state,"capture":saved}),
        dirty,
    ))
}
async fn with_network(job: &Job, live_levels: bool) -> Result<Value, Box<dyn Error>> {
    let client = tarkov_xp_reference::client()?;
    match fetch(&client, &url(job.mode, job.aid)).await? {
        Profile::Missing => Ok(json!({"state":"not_found"})),
        Profile::Found(raw) => {
            // For a batch, load the level table once with profile-levels and
            // supply it with each captured response. The default CLI does not
            // perform one repeat XP request per profile.
            let levels = if live_levels {
                tarkov_xp_reference::load(&client).await
            } else {
                tarkov_xp_reference::fallback().to_vec()
            };
            let source = serde_json::to_vec(&Payload {
                profile: &raw,
                levels: &levels,
            })?;
            sync(job, &source)
        }
    }
}
fn read_stdin() -> Result<Vec<u8>, Box<dyn Error>> {
    let mut bytes = vec![];
    std::io::stdin()
        .lock()
        .take((MAX_JSON + 1) as u64)
        .read_to_end(&mut bytes)?;
    if bytes.len() > MAX_JSON {
        return Err("raw profile input too large".into());
    }
    Ok(bytes)
}
fn parse_args(args: Vec<std::ffi::OsString>) -> Option<(Job, Source)> {
    let [history, players, mode, aid, observed, flags @ ..] = args.as_slice() else {
        return None;
    };
    let positive = |arg: &OsStr| {
        arg.to_str()?
            .parse::<i64>()
            .ok()
            .filter(|n| (1..=MAX_SAFE).contains(n))
    };
    let source = match flags {
        [] => Source::Static { live_levels: false },
        [flag] if flag == "--live-levels" => Source::Static { live_levels: true },
        [flag] if flag == "--from-stdin" => Source::Stdin,
        _ => return None,
    };
    Some((
        Job {
            progression: history.into(),
            players: players.into(),
            mode: Mode::parse(mode.to_str()?)?,
            aid: positive(aid)?,
            expected: tarkov_profile_parser::profile_updated_at(&json!(positive(observed)?))?,
        },
        source,
    ))
}
pub(crate) fn run() -> i32 {
    let Some((job, source)) = parse_args(env::args_os().skip(2).collect()) else {
        eprintln!(
            "usage: tarkov-backend sync-persistent-profile PROGRESSION_DB PLAYERS_DB regular|pve AID EXPECTED_VERSION [--from-stdin|--live-levels]"
        );
        return 2;
    };
    let result = match source {
        Source::Stdin => read_stdin().and_then(|bytes| sync(&job, &bytes)),
        Source::Static { live_levels } => tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|e| Box::new(e) as Box<dyn Error>)
            .and_then(|runtime| runtime.block_on(with_network(&job, live_levels))),
    };
    match result {
        Ok(value) => {
            println!("{value}");
            0
        }
        Err(error) => {
            eprintln!("tracked persistent profile sync: {error}");
            if error.downcast_ref::<rusqlite::Error>().is_some_and(|e| {
                matches!(
                    e.sqlite_error_code(),
                    Some(rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked)
                )
            }) {
                75
            } else {
                1
            }
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpListener,
    };
    #[test]
    fn capture_stages_preserve_results_and_original_errors() {
        let dir = env::temp_dir().join(format!("capture-{}-{}", std::process::id(), fresh_nonce()));
        let job = Job {
            progression: dir.join("history.db"),
            players: dir.join("players.db"),
            mode: Mode::Regular,
            aid: 91,
            expected: 1_800_000_000_000,
        };
        let levels = tarkov_xp_reference::fallback();
        let invalid = RawValue::from_string("{}".into()).unwrap();
        let (stage, err) = capture_raw(&job, &invalid, levels).unwrap_err();
        assert_eq!(stage, CaptureStage::Payload);
        assert_eq!(err.to_string(), "public profile identity mismatch");
        assert_eq!(
            sync_raw(&job, &invalid).unwrap_err().to_string(),
            err.to_string()
        );

        let stale =
            RawValue::from_string(r#"{"aid":91,"info":{},"updated":1700000000}"#.into()).unwrap();
        let result = capture_raw(&job, &stale, levels).unwrap();
        assert_eq!(
            result,
            json!({"state":"stale","actualUpdatedAt":1_700_000_000_000i64})
        );
        assert_eq!(sync_raw(&job, &stale).unwrap(), result);

        let raw = RawValue::from_string(r#"{"aid":91,"info":{"nickname":"Test","side":"Usec","experience":64000},"updated":1800000000}"#.into()).unwrap();
        assert_eq!(
            capture_raw(&job, &raw, levels).unwrap_err().0,
            CaptureStage::Paths
        );
        assert!(sync_raw(&job, &raw).unwrap_err().is::<std::io::Error>());
        fs::create_dir(&dir).unwrap();
        fs::File::create_new(&job.players).unwrap();
        let lock = Connection::open(&job.progression).unwrap();
        lock.execute_batch("BEGIN IMMEDIATE").unwrap();
        let (stage, err) = capture_raw(&job, &raw, levels).unwrap_err();
        let original = sync_raw(&job, &raw).unwrap_err();
        drop(lock);
        fs::remove_dir_all(dir).unwrap();
        assert_eq!(stage, CaptureStage::History);
        for error in [err, original] {
            assert_eq!(
                error
                    .downcast_ref::<rusqlite::Error>()
                    .unwrap()
                    .sqlite_error_code(),
                Some(rusqlite::ErrorCode::DatabaseBusy)
            );
        }
    }

    async fn local(response: &'static str) -> (String, tokio::task::JoinHandle<()>) {
        let socket = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = socket.local_addr().unwrap();
        let handle = tokio::spawn(async move {
            let (mut stream, _) = socket.accept().await.unwrap();
            let mut request = [0; 4096];
            let got = stream.read(&mut request).await.unwrap();
            assert!(
                String::from_utf8_lossy(&request[..got]).starts_with("GET /profile/91.json?v=")
            );
            let _ = stream.write_all(response.as_bytes()).await;
        });
        (format!("http://{addr}/profile/91.json"), handle)
    }
    #[tokio::test]
    async fn forced_profile_reads_do_not_reuse_the_same_cdn_cache_key() {
        use std::collections::HashMap;
        let _ = rustls::crypto::ring::default_provider().install_default();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let source = format!("http://{}/profile/91.json", listener.local_addr().unwrap());
        let stub = tokio::spawn(async move {
            let mut cached = HashMap::new();
            for observed in [123, 456] {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut request = Vec::new();
                while !request.ends_with(b"\r\n\r\n") {
                    let mut byte = [0];
                    stream.read_exact(&mut byte).await.unwrap();
                    request.push(byte[0]);
                    assert!(request.len() <= 4096);
                }
                let request = std::str::from_utf8(&request).unwrap();
                assert!(
                    request
                        .to_ascii_lowercase()
                        .contains("cache-control: no-cache, no-store, max-age=0")
                );
                let key = request
                    .lines()
                    .next()
                    .unwrap()
                    .split_whitespace()
                    .nth(1)
                    .unwrap()
                    .to_owned();
                assert!(
                    key.strip_prefix("/profile/91.json?v=")
                        .unwrap()
                        .parse::<i64>()
                        .is_ok()
                );
                let version = cached.entry(key).or_insert(observed);
                let body = serde_json::json!({"updated":*version}).to_string();
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                stream.write_all(response.as_bytes()).await.unwrap();
            }
            assert_eq!(cached.len(), 2);
        });
        let client = reqwest::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(2))
            .build()
            .unwrap();
        for expected in [123, 456] {
            let Profile::Found(raw) = fetch(&client, &source).await.unwrap() else {
                panic!("profile missing");
            };
            assert_eq!(
                serde_json::from_str::<Value>(raw.get()).unwrap()["updated"],
                expected
            );
        }
        stub.await.unwrap();
    }

    #[tokio::test]
    async fn concurrent_regular_failure_is_shared_but_a_later_read_retries() {
        use std::sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        };
        use tokio::sync::oneshot;

        let _ = rustls::crypto::ring::default_provider().install_default();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let source = format!("http://{}/profile/91.json", listener.local_addr().unwrap());
        let requests = Arc::new(AtomicUsize::new(0));
        let observed = requests.clone();
        let (entered_tx, entered_rx) = oneshot::channel();
        let (release_tx, release_rx) = oneshot::channel();
        let server = tokio::spawn(async move {
            let mut entered = Some(entered_tx);
            let mut release = Some(release_rx);
            for attempt in 1..=3 {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut request = Vec::new();
                while !request.ends_with(b"\r\n\r\n") {
                    let mut byte = [0];
                    stream.read_exact(&mut byte).await.unwrap();
                    request.push(byte[0]);
                    assert!(request.len() <= 4096);
                }
                assert!(request.starts_with(b"GET /profile/91.json HTTP/1.1\r\n"));
                observed.fetch_add(1, Ordering::SeqCst);
                if let Some(entered) = entered.take() {
                    entered.send(()).unwrap();
                    release.take().unwrap().await.unwrap();
                }
                let response = if attempt < 3 {
                    "HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                } else {
                    "HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n{\"aid\":91}"
                };
                stream.write_all(response.as_bytes()).await.unwrap();
            }
        });
        let client = reqwest::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(5))
            .build()
            .unwrap();
        let reads = Arc::new(PublicReads::default());
        let first = tokio::spawn({
            let reads = reads.clone();
            let client = client.clone();
            let source = source.clone();
            async move { reads.fetch(Mode::Regular, &client, source).await }
        });
        tokio::time::timeout(Duration::from_secs(5), entered_rx)
            .await
            .expect("first canonical request reached its held origin")
            .unwrap();
        let mut second = Box::pin(reads.fetch(Mode::Regular, &client, source.clone()));
        // Force actual overlap, independent of scheduler delays or sleeps.
        std::future::poll_fn(|cx| {
            assert!(std::future::Future::poll(second.as_mut(), cx).is_pending());
            std::task::Poll::Ready(())
        })
        .await;
        release_tx.send(()).unwrap();
        let (first, second) = tokio::join!(first, second);
        let error = "public profile request returned an unsuccessful status";
        assert!(matches!(first.unwrap(), Err(message) if message == error));
        assert!(matches!(second, Err(message) if message == error));
        assert_eq!(requests.load(Ordering::SeqCst), 1);
        assert!(
            matches!(reads.fetch(Mode::Regular, &client, source.clone()).await, Err(message) if message == error)
        );
        assert_eq!(requests.load(Ordering::SeqCst), 2);
        let recovered = reads.fetch(Mode::Regular, &client, source).await.unwrap();
        assert!(matches!(recovered, Profile::Found(raw) if raw.get() == "{\"aid\":91}"));
        assert_eq!(requests.load(Ordering::SeqCst), 3);
        server.await.unwrap();
    }

    #[tokio::test]
    async fn retry_only_transient_profile_read_failures() {
        let response = |status, body| {
            Ok(axum::http::Response::builder()
                .status(status)
                .body(body)
                .unwrap()
                .into())
        };
        for status in [408, 429, 500, 503, 599] {
            assert!(matches!(
                body_classified(response(status, "")).await,
                Err(ReadError::Temporary(_))
            ));
        }
        for status in [301, 400, 401, 403, 410, 499] {
            assert!(matches!(
                body_classified(response(status, "")).await,
                Err(ReadError::Other(_))
            ));
        }
        assert!(matches!(
            body_classified(response(404, "")).await,
            Ok(Profile::Missing)
        ));
        assert!(matches!(
            body_classified(response(200, "{")).await,
            Err(ReadError::Other("public profile returned invalid JSON"))
        ));
    }

    #[tokio::test]
    async fn public_profile_http_distinguishes_absence_and_bad_source_without_reading_large_body() {
        let _ = rustls::crypto::ring::default_provider().install_default();
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(2))
            .build()
            .unwrap();
        assert_eq!(
            url(Mode::Regular, 91),
            "https://players.tarkov.dev/profile/91.json"
        );
        assert_eq!(url(Mode::Pve, 91), "https://players.tarkov.dev/pve/91.json");
        let (source, task) = local("HTTP/1.1 404 Not Found\r\nConnection: close\r\n\r\n").await;
        assert!(matches!(
            fetch(&client, &source).await.unwrap(),
            Profile::Missing
        ));
        task.await.unwrap();
        let (source,task)=local("HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: application/json\r\n\r\n{\"aid\":91}").await;
        assert!(
            matches!(fetch(&client,&source).await.unwrap(),Profile::Found(raw) if raw.get()=="{\"aid\":91}")
        );
        task.await.unwrap();
        let (source, task) =
            local("HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: 9000000\r\n\r\n").await;
        assert_eq!(
            fetch(&client, &source).await.err(),
            Some("public profile response is too large")
        );
        task.await.unwrap();
    }
}
