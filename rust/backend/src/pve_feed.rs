use crate::{now_ms, snapshot_normalization::Mode, tarkov_profile_parser, tarkov_xp_reference};
use reqwest::{StatusCode, header};
use ring::rand::{SecureRandom, SystemRandom};
use rusqlite::{Connection, OpenFlags, OptionalExtension, TransactionBehavior, params};
use serde::{
    Serialize,
    de::{self, MapAccess, Visitor},
};
use serde_json::{Value, value::RawValue};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    env,
    error::Error,
    fmt,
    fs::{self, File, OpenOptions},
    io::{BufReader, BufWriter, Read, Seek, Write},
    path::{Path, PathBuf},
    time::Duration,
};

type AnyResult<T> = Result<T, Box<dyn Error>>;
pub(crate) const FEED: &str = "https://players.tarkov.dev/pve/updated.json";
pub(crate) const REGULAR_FEED: &str = "https://players.tarkov.dev/profile/updated.json";
impl Mode {
    pub(crate) fn feed_url(self) -> &'static str {
        match self {
            Mode::Pve => FEED,
            Mode::Regular => REGULAR_FEED,
        }
    }
    pub(crate) fn feed_label(self) -> &'static str {
        match self {
            Mode::Pve => "PvE",
            Mode::Regular => "Regular",
        }
    }
}
const POLICY: &str = "tracked-versions-v2";
const DAY: i64 = 86_400_000;
const MOSCOW: i64 = 3 * 3_600_000;
const CUTOFF: i64 = 1_763_154_000_000;
const LEASE_AGE: i64 = 30 * 60_000;
const LIMIT: u64 = 128 * 1024 * 1024;
const MAX_SAFE: f64 = 9_007_199_254_740_991.0;

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS pve_profile_sync_queue (
  aid INTEGER PRIMARY KEY, feed_updated_at INTEGER NOT NULL,
  status TEXT NOT NULL CHECK (status IN ('pending','completed','not_found','stale','skipped','error')),
  attempts INTEGER NOT NULL DEFAULT 0, http_status INTEGER, error TEXT, last_run_id TEXT, updated_at INTEGER NOT NULL);
CREATE INDEX IF NOT EXISTS idx_pve_profile_sync_queue_status ON pve_profile_sync_queue(status,aid);
CREATE TABLE IF NOT EXISTS pve_profile_sync_lease (id INTEGER PRIMARY KEY CHECK(id=1),owner TEXT NOT NULL,heartbeat_at INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS pve_profile_sync_meta (key TEXT PRIMARY KEY,value TEXT NOT NULL);";
const UPSERT: &str = "INSERT INTO {mode}_profile_sync_queue
    (aid,feed_updated_at,status,updated_at) VALUES(?1,?2,'pending',?3)
  ON CONFLICT(aid) DO UPDATE SET feed_updated_at=MAX(feed_updated_at,excluded.feed_updated_at),
    status='pending',attempts=0,http_status=NULL,error=NULL,last_run_id=NULL,updated_at=excluded.updated_at{stale}
  WHERE excluded.feed_updated_at>feed_updated_at OR (status='completed' AND ?4<feed_updated_at)";
pub(crate) const CAPTURE_FAILURE: &str = "public profile capture failed";
pub(crate) const CURRENT_PUBLICATION_UNCONFIRMED: &str = "current profile publication unconfirmed";
const COMPLETE: &str = "UPDATE {mode}_profile_sync_queue SET status='completed',error=NULL,http_status=NULL,updated_at=?1{stale}
  WHERE (status<>'completed' OR error IS NOT NULL) AND EXISTS(
  SELECT 1 FROM progression_sync.progression_snapshots s WHERE s.mode='{mode}' AND s.cycle_id='persistent'
    AND s.aid={mode}_profile_sync_queue.aid AND s.profile_updated_at>={mode}_profile_sync_queue.feed_updated_at)
  AND {settled}";
#[derive(Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Counts {
    #[serde(skip_serializing_if = "Option::is_none")]
    pve_players: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    regular_players: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    bootstrapping: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    bootstrap_unknown_ignored: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) tracked_excluded: Option<usize>,
    source_entries: usize,
    invalid_entries: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    before_feed_cutoff: Option<usize>,
    pub(crate) tracked_in_feed: usize,
    unknown_in_feed: usize,
    excluded: usize,
    up_to_date: usize,
    old_unknown_ignored: usize,
    eligible: usize,
    new_profiles: usize,
    updated_profiles: usize,
    queued_versions: usize,
    queued_new_profiles: usize,
    queued_updated_profiles: usize,
    pub(crate) previous_watermark: Option<i64>,
    watermark: Option<i64>,
    max_feed_updated_at: i64,
    polled_at: i64,
    pub(crate) feed_not_modified: bool,
    feed_http_status: u16,
}
#[derive(Clone, Copy)]
struct Tracked {
    current: i64,
    snapshot: Option<i64>,
}
#[derive(Default)]
struct Plan {
    counts: Counts,
    pending: BTreeMap<i64, (i64, bool)>,
}
struct Scan<'a> {
    mode: Mode,
    tracked: &'a HashMap<i64, Tracked>,
    excluded: &'a HashSet<i64>,
    started: i64,
}
fn positive(v: Option<f64>) -> Option<i64> {
    v.filter(|n| n.fract() == 0.0 && (1.0..=MAX_SAFE).contains(n))
        .map(|n| n as i64)
}
fn timestamp(v: Option<f64>) -> Option<i64> {
    positive(v).map(|n| if n < 1_000_000_000_000 { n * 1000 } else { n })
}
impl Plan {
    fn insert(&mut self, aid: i64, version: i64, new: bool) {
        let cur = self.pending.entry(aid).or_insert((version, new));
        if cur.0 < version {
            *cur = (version, new);
        }
    }
    fn observe(
        &mut self,
        scan: &Scan<'_>,
        key: String,
        raw: &RawValue,
    ) -> Result<(), &'static str> {
        let value: Value = serde_json::from_str(raw.get()).map_err(|_| "invalid feed timestamp")?;
        if !matches!(value, Value::Number(_) | Value::String(_)) {
            return Err("unsupported feed timestamp");
        }
        let c = &mut self.counts;
        c.source_entries += 1;
        let aid = positive(tarkov_profile_parser::number(&Value::String(key)));
        let version = timestamp(tarkov_profile_parser::number(&value));
        let (Some(aid), Some(version)) = (aid, version) else {
            c.invalid_entries += 1;
            return Ok(());
        };
        c.max_feed_updated_at = c.max_feed_updated_at.max(version);
        if matches!(scan.mode, Mode::Pve) && version < CUTOFF {
            *c.before_feed_cutoff.get_or_insert(0) += 1;
            return Ok(());
        }
        let tracked = scan.tracked.get(&aid);
        if tracked.is_some() {
            c.tracked_in_feed += 1;
        } else {
            c.unknown_in_feed += 1;
        }
        if scan.excluded.contains(&aid) {
            c.excluded += 1;
            if tracked.is_some() && matches!(scan.mode, Mode::Regular) {
                *c.tracked_excluded.get_or_insert(0) += 1;
            }
            return Ok(());
        }
        if tracked.is_some_and(|p| version <= p.snapshot.unwrap_or_default()) {
            c.up_to_date += 1;
            return Ok(());
        }
        let new = tracked.is_none();
        if version > scan.started || (new && version < scan.started - DAY) {
            if !new && matches!(scan.mode, Mode::Regular) {
                c.up_to_date += 1;
            } else {
                c.old_unknown_ignored += 1;
            }
            return Ok(());
        }
        c.eligible += 1;
        if new {
            c.new_profiles += 1;
        } else {
            c.updated_profiles += 1;
        }
        self.insert(aid, version, new);
        Ok(())
    }
}
struct Entries<F>(F);
impl<'de, F: FnMut(String, &RawValue) -> Result<(), &'static str>> Visitor<'de> for Entries<F> {
    type Value = ();
    fn expecting(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.write_str("a public profile feed object")
    }
    fn visit_map<A: MapAccess<'de>>(mut self, mut map: A) -> Result<(), A::Error> {
        while let Some((key, raw)) = map.next_entry::<String, Box<RawValue>>()? {
            (self.0)(key, &raw).map_err(de::Error::custom)?;
        }
        Ok(())
    }
}
pub(crate) fn feed_entries(
    input: &mut dyn Read,
    visit: impl FnMut(String, &RawValue) -> Result<(), &'static str>,
) -> serde_json::Result<()> {
    bounded_entries(input, visit, LIMIT)
}
fn bounded_entries(
    input: &mut dyn Read,
    visit: impl FnMut(String, &RawValue) -> Result<(), &'static str>,
    limit: u64,
) -> serde_json::Result<()> {
    // A staged file can grow after open; count bytes actually read, including trailing whitespace.
    let mut bounded = input.take(limit + 1);
    let mut input = BufReader::new(&mut bounded);
    {
        use std::io::BufRead;
        if input
            .fill_buf()
            .map_err(serde_json::Error::io)?
            .starts_with(&[0xEF, 0xBB, 0xBF])
        {
            input.consume(3);
        }
    }
    let mut parser = serde_json::Deserializer::from_reader(input);
    use serde::de::Deserializer;
    parser.deserialize_map(Entries(visit))?;
    parser.end()?;
    if bounded.limit() == 0 {
        return Err(serde_json::Error::io(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "feed exceeded maximum size",
        )));
    }
    Ok(())
}
fn parse(input: &mut dyn Read, scan: &Scan<'_>) -> serde_json::Result<Plan> {
    let mut plan = Plan::default();
    feed_entries(input, |key, raw| plan.observe(scan, key, raw))?;
    Ok(plan)
}
pub(crate) fn connect_mode(
    players: &Path,
    progression: &Path,
    mode: Mode,
) -> AnyResult<Connection> {
    let players = players.canonicalize()?;
    let progression = progression.canonicalize()?;
    if players == progression {
        return Err("players and progression must use separate databases".into());
    }
    let progression =
        url::Url::from_file_path(progression).map_err(|_| "invalid progression database path")?;
    let db = Connection::open_with_flags(
        players,
        OpenFlags::SQLITE_OPEN_READ_WRITE
            | OpenFlags::SQLITE_OPEN_URI
            | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    db.busy_timeout(Duration::from_millis(250))?;
    db.execute(
        "ATTACH DATABASE ?1 AS progression_sync",
        [format!("{progression}?mode=ro")],
    )?;
    db.prepare(match mode {
        Mode::Regular => "SELECT aid,profile_updated_at FROM players LIMIT 0",
        Mode::Pve => "SELECT aid,mode,profile_updated_at FROM mode_players LIMIT 0",
    })?;
    db.prepare("SELECT aid,mode,cycle_id,profile_updated_at FROM progression_sync.progression_snapshots LIMIT 0")?;
    db.prepare("SELECT aid FROM excluded_players LIMIT 0")?;
    Ok(db)
}
pub(crate) fn read_mode_meta(
    db: &Connection,
    key: &str,
    mode: Mode,
) -> rusqlite::Result<Option<String>> {
    let name = mode.as_str();
    db.query_row(
        &format!("SELECT value FROM {name}_profile_sync_meta WHERE key=?1"),
        [key],
        |r| r.get(0),
    )
    .optional()
}
pub(crate) fn set_mode_meta(
    db: &Connection,
    key: &str,
    value: &str,
    mode: Mode,
) -> rusqlite::Result<()> {
    let name = mode.as_str();
    db.execute(
        &format!(
            "INSERT INTO {name}_profile_sync_meta VALUES(?1,?2)
      ON CONFLICT(key) DO UPDATE SET value=excluded.value"
        ),
        params![key, value],
    )?;
    Ok(())
}
fn remove_mode_meta(db: &Connection, key: &str, mode: Mode) -> rusqlite::Result<()> {
    let name = mode.as_str();
    db.execute(
        &format!("DELETE FROM {name}_profile_sync_meta WHERE key=?1"),
        [key],
    )?;
    Ok(())
}
const REGULAR_SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS regular_profile_sync_queue (
  aid INTEGER PRIMARY KEY, feed_updated_at INTEGER NOT NULL,
  status TEXT NOT NULL CHECK (status IN ('pending','completed','not_found','error')),
  attempts INTEGER NOT NULL DEFAULT 0, http_status INTEGER, error TEXT, stale_version INTEGER,
  last_run_id TEXT, updated_at INTEGER NOT NULL);
CREATE INDEX IF NOT EXISTS idx_regular_profile_sync_queue_status ON regular_profile_sync_queue(status,aid);
CREATE TABLE IF NOT EXISTS regular_profile_sync_lease (id INTEGER PRIMARY KEY CHECK(id=1),owner TEXT NOT NULL,heartbeat_at INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS regular_profile_sync_meta (key TEXT PRIMARY KEY,value TEXT NOT NULL);";
pub(crate) struct Lease {
    pub(crate) owner: String,
    pub(crate) db: Connection,
    mode: Mode,
}
impl Lease {
    pub(crate) fn get_mode(db: Connection, now: i64, mode: Mode) -> AnyResult<Self> {
        let owner = token()?;
        let (key, schema) = match mode {
            Mode::Pve => ("PVE_PROFILE_SYNC_LEASE_MS", SCHEMA),
            Mode::Regular => ("REGULAR_PROFILE_SYNC_LEASE_MS", REGULAR_SCHEMA),
        };
        let age = env::var(key)
            .ok()
            .filter(|v| !v.is_empty())
            .map(|v| v.parse::<i64>())
            .transpose()?
            .unwrap_or(LEASE_AGE);
        if !(60_000..=DAY).contains(&age) {
            return Err(format!("{key} out of range").into());
        }
        db.execute_batch(schema)?;
        let prefix = mode.as_str();
        if db.execute(
            &format!(
                "INSERT INTO {prefix}_profile_sync_lease VALUES(1,?1,?2)
          ON CONFLICT(id) DO UPDATE SET owner=excluded.owner,heartbeat_at=excluded.heartbeat_at
          WHERE heartbeat_at<?3"
            ),
            params![owner, now, now - age],
        )? != 1
        {
            let label = match mode {
                Mode::Pve => "PvE",
                Mode::Regular => "regular",
            };
            return Err(format!("another {label} profile sync is active").into());
        }
        let lease = Self { owner, db, mode };
        // Migrate old queues with the existing pending rows and lease held.
        if matches!(mode,Mode::Regular) && !lease.db.query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('regular_profile_sync_queue') WHERE name='stale_version')",
            [],|r|r.get::<_,bool>(0))? {
            lease.db.execute("ALTER TABLE regular_profile_sync_queue ADD COLUMN stale_version INTEGER",[])?;
        }
        Ok(lease)
    }
}
impl Drop for Lease {
    fn drop(&mut self) {
        let _ = self.db.execute(
            &format!(
                "DELETE FROM {}_profile_sync_lease WHERE id=1 AND owner=?1",
                self.mode.as_str()
            ),
            [&self.owner],
        );
    }
}
pub(crate) fn token() -> AnyResult<String> {
    let mut data = [0u8; 16];
    SystemRandom::new()
        .fill(&mut data)
        .map_err(|_| "entropy unavailable")?;
    Ok(data.iter().map(|b| format!("{b:02x}")).collect())
}
struct Spool(PathBuf);
impl Drop for Spool {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}
fn open_spool() -> AnyResult<(Spool, File)> {
    let path = env::temp_dir().join(format!("tarkov-profile-feed-{}", token()?));
    let mut flags = OpenOptions::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        flags.mode(0o600);
    }
    let file = flags.read(true).write(true).create_new(true).open(&path)?;
    Ok((Spool(path), file))
}
#[derive(Default)]
pub(crate) struct Validators {
    pub(crate) etag: Option<String>,
    pub(crate) last_modified: Option<String>,
}
pub(crate) struct Feed {
    pub(crate) validators: Validators,
    // Only private HTTP/stdin spools have an unlink guard. Night owns its staged files.
    body: Option<(File, Option<Spool>)>,
}
impl Feed {
    pub(crate) fn read(&mut self) -> Option<&mut File> {
        self.body.as_mut().map(|(file, _)| file)
    }
}
fn check_limit(size: u64) -> AnyResult<()> {
    if size > LIMIT {
        return Err("public profile feed exceeded maximum size".into());
    }
    Ok(())
}
pub(crate) fn spool_input(input: &mut dyn Read) -> AnyResult<Feed> {
    let (path, mut raw) = open_spool()?;
    let mut out = BufWriter::with_capacity(65_536, &mut raw);
    check_limit(std::io::copy(&mut input.take(LIMIT + 1), &mut out)?)?;
    out.flush()?;
    drop(out);
    raw.rewind()?;
    Ok(Feed {
        validators: Validators::default(),
        body: Some((raw, Some(path))),
    })
}
pub(crate) async fn download(
    client: &reqwest::Client,
    endpoint: &str,
    caller: &Validators,
    now: i64,
) -> AnyResult<Feed> {
    if crate::night_ranges::enabled() {
        return match crate::night_ranges::feed(endpoint, caller.etag.as_deref())? {
            None => Ok(Feed {
                validators: Validators::default(),
                body: None,
            }),
            Some((file, tag)) => Ok(Feed {
                validators: Validators {
                    etag: Some(tag),
                    last_modified: None,
                },
                body: Some((file, None)),
            }),
        };
    }
    let mut url = url::Url::parse(endpoint).map_err(|_| "invalid public feed endpoint")?;
    let params = url
        .query_pairs()
        .into_owned()
        .filter(|(key, _)| key != "v")
        .collect::<Vec<_>>();
    url.set_query(None);
    url.query_pairs_mut()
        .extend_pairs(params)
        .append_pair("v", &now.div_euclid(900_000).to_string());
    let mut request = client
        .get(url)
        .header(header::ACCEPT, "application/json")
        .header(header::CACHE_CONTROL, "no-cache, no-store, max-age=0")
        .timeout(Duration::from_secs(30));
    if let Some(value) = &caller.etag {
        request = request.header(header::IF_NONE_MATCH, value);
    } else if let Some(value) = &caller.last_modified {
        request = request.header(header::IF_MODIFIED_SINCE, value);
    }
    let mut response = if crate::night_ranges::untar(endpoint) {
        crate::night_ranges::download(request, false).await?
    } else {
        request
            .send()
            .await
            .map_err(|_| "public profile feed request failed")?
    };
    if response.status() == StatusCode::NOT_MODIFIED {
        if caller.etag.is_some() || caller.last_modified.is_some() {
            return Ok(Feed {
                validators: Validators::default(),
                body: None,
            });
        }
        return Err(FeedStatus(StatusCode::NOT_MODIFIED).into());
    }
    if response.status() != StatusCode::OK {
        return Err(FeedStatus(response.status()).into());
    }
    check_limit(response.content_length().unwrap_or(0))?;
    let fields = response.headers();
    let text = |name| {
        fields
            .get(name)
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned)
    };
    let validators = Validators {
        etag: text(header::ETAG),
        last_modified: text(header::LAST_MODIFIED),
    };
    let (path, mut raw) = open_spool()?;
    let mut out = BufWriter::with_capacity(65_536, &mut raw);
    let mut size = 0u64;
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| "public profile feed download interrupted")?
    {
        size = size.saturating_add(chunk.len() as u64);
        check_limit(size)?;
        out.write_all(&chunk)?;
    }
    out.flush()?;
    drop(out);
    raw.rewind()?;
    Ok(Feed {
        validators,
        body: Some((raw, Some(path))),
    })
}
fn tracked_players(mode: Mode) -> (&'static str, &'static str) {
    match mode {
        Mode::Pve => ("mode_players", "p.mode='pve'"),
        Mode::Regular => ("players", "TRUE"),
    }
}

pub(crate) fn capture_settled(mode: Mode, queue: &str) -> String {
    let (table, scope) = tracked_players(mode);
    // History is committed before current publication. Only a saved local capture
    // failure needs both witnesses. Keep normal history-only admissions unchanged.
    format!(
        "CASE WHEN {queue}.status='error' AND {queue}.error IN
         ('{CAPTURE_FAILURE}', '{CURRENT_PUBLICATION_UNCONFIRMED}') THEN EXISTS(
         SELECT 1 FROM {table} p WHERE {scope} AND p.aid={queue}.aid
         AND p.profile_updated_at>={queue}.feed_updated_at) ELSE 1 END"
    )
}

fn tracked(db: &rusqlite::Transaction<'_>, mode: Mode) -> rusqlite::Result<HashMap<i64, Tracked>> {
    let (table, scope) = tracked_players(mode);
    let name = mode.as_str();
    let mut query = db.prepare(&format!(
        "SELECT p.aid,COALESCE(p.profile_updated_at,0) FROM {table} p WHERE {scope}"
    ))?;

    let mut profiles = query
        .query_map([], |r| {
            Ok((
                r.get(0)?,
                Tracked {
                    current: r.get(1)?,
                    snapshot: None,
                },
            ))
        })?
        .collect::<rusqlite::Result<HashMap<_, _>>>()?;
    // Stream the covering identity/time index once. Profile index order is
    // unrelated to aid, so individual MAX probes churn the SQLite page cache.
    if !profiles.is_empty() {
        let mut latest = db.prepare(
            "SELECT aid,MAX(profile_updated_at) FROM progression_sync.progression_snapshots
             WHERE mode=?1 AND cycle_id='persistent' GROUP BY aid",
        )?;
        let mut rows = latest.query([name])?;
        while let Some(row) = rows.next()? {
            if let Some(profile) = profiles.get_mut(&row.get::<_, i64>(0)?) {
                profile.snapshot = row.get(1)?;
            }
        }
    }
    Ok(profiles)
}
fn count_unblocked_tracked(db: &Connection, mode: Mode) -> rusqlite::Result<usize> {
    let (table, scope) = tracked_players(mode);
    let count: i64 = db.query_row(
        &format!(
            "SELECT COUNT(*) FROM {table} p WHERE {scope}
             AND NOT EXISTS(SELECT 1 FROM excluded_players e WHERE e.aid=p.aid)"
        ),
        [],
        |r| r.get(0),
    )?;
    usize::try_from(count).map_err(|_| rusqlite::Error::IntegralValueOutOfRange(0, count))
}

fn excluded(db: &Connection) -> rusqlite::Result<HashSet<i64>> {
    let mut query = db.prepare("SELECT aid FROM excluded_players")?;
    query.query_map([], |r| r.get(0))?.collect()
}
fn apply(lease: &mut Lease, mut feed: Feed, started: i64, source: bool) -> AnyResult<Counts> {
    let mode = lease.mode;
    let name = mode.as_str();
    let unchanged = feed.body.is_none();
    // Finish parsing the bounded feed before obtaining a write lock.
    let (mut plan, count) = if let Some((raw, _)) = &mut feed.body {
        let read = lease.db.transaction()?;
        let current = tracked(&read, mode)?;
        let blocked = excluded(&read)?;
        read.commit()?;
        let scan = Scan {
            mode,
            tracked: &current,
            excluded: &blocked,
            started,
        };
        let plan = parse(raw, &scan).map_err(|e| {
            format!(
                "invalid {} feed at line {} column {}",
                mode.feed_label(),
                e.line(),
                e.column()
            )
        })?;
        (
            plan,
            current.keys().filter(|aid| !blocked.contains(aid)).count(),
        )
    } else {
        // A validated 304 has no document to scan; the pre-lock view only supplies a count.
        // The mandatory under-lock profile/snapshot reconciliation below still runs.
        (Plan::default(), count_unblocked_tracked(&lease.db, mode)?)
    };
    let changed = now_ms();
    let tx = lease
        .db
        .transaction_with_behavior(TransactionBehavior::Immediate)?;
    if tx.execute(
        &format!("UPDATE {name}_profile_sync_lease SET heartbeat_at=?1 WHERE id=1 AND owner=?2"),
        params![changed, lease.owner],
    )? != 1
    {
        return Err(format!("{} profile sync lease was lost", mode.feed_label()).into());
    }
    let previous = read_mode_meta(&tx, "feed_watermark", mode)?
        .and_then(|n| n.parse::<f64>().ok())
        .and_then(|n| timestamp(Some(n)));
    plan.counts.previous_watermark = previous;
    match mode {
        Mode::Pve => {
            plan.counts.pve_players = Some(count);
            plan.counts.before_feed_cutoff.get_or_insert(0);
        }
        Mode::Regular => {
            plan.counts.regular_players = Some(count);
            plan.counts.bootstrapping = Some(previous.is_none());
            plan.counts.bootstrap_unknown_ignored = Some(0);
            plan.counts.tracked_excluded.get_or_insert(0);
        }
    }
    plan.counts.polled_at = changed;
    plan.counts.feed_not_modified = unchanged;
    plan.counts.feed_http_status = if unchanged { 304 } else { 200 };
    if unchanged {
        plan.counts.max_feed_updated_at = previous.unwrap_or_default();
    }
    // Read the latest state under the write lock; a live capture can advance a
    // profile while the feed body was downloading or being parsed.
    let current = tracked(&tx, mode)?;
    let blocked = excluded(&tx)?;
    let mut queued = if matches!(mode, Mode::Pve) {
        Some(tx.prepare("SELECT feed_updated_at FROM pve_profile_sync_queue WHERE aid=?1")?)
    } else {
        None
    };
    for (aid, profile) in &current {
        if blocked.contains(aid) || (matches!(mode, Mode::Pve) && profile.current < CUTOFF) {
            continue;
        }
        let target = match queued.as_mut() {
            Some(queued) => profile.current.max(
                queued
                    .query_row([aid], |r| r.get(0))
                    .optional()?
                    .unwrap_or(0),
            ),
            None if profile.current > 0 => profile.current,
            None if profile.snapshot.is_none() => 1,
            None => 0,
        };
        if target > profile.snapshot.unwrap_or_default() {
            let item = plan.pending.entry(*aid).or_insert((target, false));
            item.0 = item.0.max(target);
        }
    }
    drop(queued);
    let stale = if matches!(mode, Mode::Regular) {
        ",stale_version=NULL"
    } else {
        ""
    };
    let mut upsert = tx.prepare(&UPSERT.replace("{mode}", name).replace("{stale}", stale))?;
    for (aid, (version, new)) in plan.pending {
        if blocked.contains(&aid) {
            continue;
        }
        let snapshot = current
            .get(&aid)
            .and_then(|x| x.snapshot)
            .unwrap_or_default();
        if snapshot >= version {
            continue;
        }
        let changes = upsert.execute(params![aid, version, changed, snapshot])?;
        plan.counts.queued_versions += changes;
        if new {
            plan.counts.queued_new_profiles += changes;
        } else {
            plan.counts.queued_updated_profiles += changes;
        }
    }
    drop(upsert);
    tx.execute(
        &format!(
            "DELETE FROM {name}_profile_sync_queue WHERE aid IN (SELECT aid FROM excluded_players)"
        ),
        [],
    )?;
    let queue = format!("{name}_profile_sync_queue");
    tx.execute(
        &COMPLETE
            .replace("{mode}", name)
            .replace("{stale}", stale)
            .replace("{settled}", &capture_settled(mode, &queue)),
        [changed],
    )?;
    let day = (changed + MOSCOW).div_euclid(DAY) * DAY - MOSCOW;
    let retry = match mode {
        Mode::Pve => {
            "UPDATE pve_profile_sync_queue SET status='pending',last_run_id=NULL
        WHERE status='stale' AND updated_at<?1"
        }
        Mode::Regular => {
            "UPDATE regular_profile_sync_queue SET stale_version=NULL,last_run_id=NULL
        WHERE status='error' AND stale_version IS NOT NULL AND updated_at<?1"
        }
    };
    tx.execute(retry, [day])?;
    let c = &mut plan.counts;
    c.watermark = if c.max_feed_updated_at > 0 {
        Some(previous.unwrap_or_default().max(c.max_feed_updated_at))
    } else {
        previous
    };
    if let Some(watermark) = c.watermark {
        set_mode_meta(&tx, "feed_watermark", &watermark.to_string(), mode)?;
    }
    for (key, value) in [
        ("last_poll_at", changed.to_string()),
        (
            "last_feed_max_updated_at",
            c.max_feed_updated_at.to_string(),
        ),
        ("last_feed_http_status", c.feed_http_status.to_string()),
    ] {
        set_mode_meta(&tx, key, &value, mode)?;
    }
    // Offline imports must not bless the public source's validators.
    if source {
        set_mode_meta(&tx, "feed_source_url", mode.feed_url(), mode)?;
        set_mode_meta(&tx, "feed_policy", POLICY, mode)?;
    }
    if !unchanged {
        for (key, value) in [
            ("feed_etag", feed.validators.etag),
            ("feed_last_modified", feed.validators.last_modified),
        ] {
            if let Some(value) = value.as_deref() {
                set_mode_meta(&tx, key, value, mode)?;
            } else {
                remove_mode_meta(&tx, key, mode)?;
            }
        }
    }
    tx.commit()?;
    Ok(plan.counts)
}
#[derive(Debug)]
struct FeedStatus(StatusCode);
impl fmt::Display for FeedStatus {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(out, "public feed rejected HTTP {}", self.0.as_u16())
    }
}
impl Error for FeedStatus {}
pub(crate) fn retryable(error: &(dyn Error + 'static)) -> bool {
    error.downcast_ref::<FeedStatus>().is_none_or(|error| {
        error.0 == StatusCode::REQUEST_TIMEOUT
            || error.0 == StatusCode::TOO_MANY_REQUESTS
            || error.0.is_server_error()
    })
}
pub(crate) async fn poll(
    lease: &mut Lease,
    client: &reqwest::Client,
    endpoint: &str,
    started: i64,
) -> AnyResult<Counts> {
    let mode = lease.mode;
    let matching = read_mode_meta(&lease.db, "feed_source_url", mode)?.as_deref()
        == Some(mode.feed_url())
        && read_mode_meta(&lease.db, "feed_policy", mode)?.as_deref() == Some(POLICY);
    let validators = if matching {
        Validators {
            etag: read_mode_meta(&lease.db, "feed_etag", mode)?.filter(|s| !s.is_empty()),
            last_modified: read_mode_meta(&lease.db, "feed_last_modified", mode)?
                .filter(|s| !s.is_empty()),
        }
    } else {
        Validators::default()
    };
    let feed = download(client, endpoint, &validators, started).await?;
    apply(lease, feed, started, true)
}
fn work(players: &Path, progression: &Path, offline: bool, mode: Mode) -> AnyResult<Counts> {
    let started = now_ms();
    let mut lease = Lease::get_mode(connect_mode(players, progression, mode)?, started, mode)?;
    if offline {
        let feed = spool_input(&mut std::io::stdin().lock())?;
        apply(&mut lease, feed, started, false)
    } else {
        let client = tarkov_xp_reference::client()?;
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?
            .block_on(poll(&mut lease, &client, mode.feed_url(), started))
    }
}

pub(crate) fn run() -> i32 {
    run_mode(Mode::Pve)
}
pub(crate) fn run_regular() -> i32 {
    run_mode(Mode::Regular)
}
fn run_mode(mode: Mode) -> i32 {
    let args: Vec<_> = env::args_os().skip(2).collect();
    let (players, progression, offline) = match args.as_slice() {
        [players, progression] => (players, progression, false),
        [players, progression, flag] if flag == "--from-stdin" => (players, progression, true),
        _ => {
            eprintln!(
                "usage: tarkov-backend reconcile-{}-profile-feed PLAYERS PROGRESSION [--from-stdin]",
                mode.as_str()
            );
            return 2;
        }
    };
    match work(Path::new(players), Path::new(progression), offline, mode) {
        Ok(counts) => {
            crate::log_json(&serde_json::to_value(counts).expect("serializable feed counters"));
            0
        }
        Err(error) => {
            eprintln!("{} profile feed failed: {error}", mode.feed_label());
            if error
                .downcast_ref::<rusqlite::Error>()
                .and_then(rusqlite::Error::sqlite_error_code)
                .is_some_and(|c| {
                    matches!(
                        c,
                        rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked
                    )
                })
            {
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
    use std::{io::BufRead, net::TcpListener, thread};

    #[test]
    fn tracked_keeps_only_latest_persistent_snapshot_for_existing_profiles() {
        let mut db = Connection::open_in_memory().unwrap();
        db.execute_batch(
            "ATTACH ':memory:' AS progression_sync;
             CREATE TABLE players(aid INTEGER PRIMARY KEY,profile_updated_at INTEGER);
             CREATE TABLE mode_players(mode TEXT,aid INTEGER,profile_updated_at INTEGER);
             CREATE TABLE progression_sync.progression_snapshots(mode TEXT,cycle_id TEXT,aid INTEGER,profile_updated_at INTEGER);
             INSERT INTO players VALUES(1,11),(2,NULL);
             INSERT INTO mode_players VALUES('pve',1,21),('arena',2,33);
             INSERT INTO progression_sync.progression_snapshots VALUES
               ('regular','persistent',1,13),('regular','persistent',1,9),
               ('regular','persistent',3,20),('regular','other',2,99),
               ('pve','persistent',1,22);",
        ).unwrap();
        let tx = db.transaction().unwrap();
        let regular = tracked(&tx, Mode::Regular).unwrap();
        assert_eq!(regular.len(), 2);
        assert_eq!(regular[&1].snapshot, Some(13));
        assert_eq!((regular[&2].current, regular[&2].snapshot), (0, None));
        let pve = tracked(&tx, Mode::Pve).unwrap();
        assert_eq!(pve.len(), 1);
        assert_eq!((pve[&1].current, pve[&1].snapshot), (21, Some(22)));
    }

    fn upstream(response: &'static str) -> (String, thread::JoinHandle<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/pve/updated.json", listener.local_addr().unwrap());
        let task = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(3)))
                .unwrap();
            let mut reader = BufReader::new(&stream);
            let mut headers = String::new();
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap() == 0 || line == "\r\n" {
                    break;
                }
                headers.push_str(&line);
            }
            stream.write_all(response.as_bytes()).unwrap();
            headers.to_ascii_lowercase()
        });
        (url, task)
    }

    #[test]
    fn bounded_body_counts_bom_and_trailing_whitespace_and_requires_exact_eof() {
        let doc = b"\xef\xbb\xbf{\"1\":2}  ";
        let parse = |mut bytes: &[u8], limit| bounded_entries(&mut bytes, |_, _| Ok(()), limit);
        parse(doc, doc.len() as u64).unwrap();
        assert!(parse(doc, doc.len() as u64 - 1).is_err());
        assert!(parse(b"{} x", 4).is_err());
        assert!(parse(b"[1]", 3).is_err());
        assert!(parse(b"{\"1\":", 5).is_err());
    }

    #[test]
    fn not_modified_counts_unblocked_mode_profiles_and_still_reconciles_the_queue() {
        for mode in [Mode::Regular, Mode::Pve] {
            let db = Connection::open_in_memory().unwrap();
            db.execute_batch(
                "ATTACH ':memory:' AS progression_sync;
                 CREATE TABLE players(aid INTEGER PRIMARY KEY, profile_updated_at INTEGER);
                 CREATE TABLE mode_players(mode TEXT NOT NULL, aid INTEGER NOT NULL,
                     profile_updated_at INTEGER, PRIMARY KEY(mode, aid));
                 CREATE TABLE excluded_players(aid INTEGER PRIMARY KEY);
                 CREATE TABLE progression_sync.progression_snapshots(mode TEXT, cycle_id TEXT,
                     aid INTEGER, profile_updated_at INTEGER);
                 INSERT INTO excluded_players VALUES(2),(99);",
            )
            .unwrap();
            let started = now_ms();
            let version = CUTOFF + 1_000;
            db.execute("INSERT INTO players VALUES(1,?1),(2,?1),(3,?1)", [version])
                .unwrap();
            db.execute(
                "INSERT INTO mode_players VALUES('pve',1,?1),('pve',2,?1),('pve',3,?1),
                     ('other',3,?1),('other',4,?1)",
                [version],
            )
            .unwrap();
            db.execute(
                "INSERT INTO progression_sync.progression_snapshots
                    VALUES(?1,'persistent',1,?2),(?1,'persistent',3,?2-1)",
                params![mode.as_str(), version],
            )
            .unwrap();
            let mut lease = Lease::get_mode(db, started, mode).unwrap();
            let queue = format!("{}_profile_sync_queue", mode.as_str());
            lease
                .db
                .execute(
                    &format!(
                        "INSERT INTO {queue}(aid,feed_updated_at,status,updated_at)
                 VALUES(2,?1,'pending',?1)"
                    ),
                    [version],
                )
                .unwrap();
            set_mode_meta(&lease.db, "feed_watermark", &version.to_string(), mode).unwrap();
            set_mode_meta(&lease.db, "feed_etag", "unchanged", mode).unwrap();
            let counts = apply(
                &mut lease,
                Feed {
                    validators: Validators::default(),
                    body: None,
                },
                started,
                true,
            )
            .unwrap();
            assert_eq!(counts.feed_http_status, 304);
            assert!(counts.feed_not_modified);
            assert_eq!(counts.source_entries, 0);
            assert_eq!(counts.watermark, Some(version));
            assert_eq!(counts.queued_updated_profiles, 1);
            assert_eq!(
                counts.regular_players,
                matches!(mode, Mode::Regular).then_some(2)
            );
            assert_eq!(counts.pve_players, matches!(mode, Mode::Pve).then_some(2));
            assert_eq!(
                read_mode_meta(&lease.db, "feed_etag", mode)
                    .unwrap()
                    .as_deref(),
                Some("unchanged")
            );
            let rows = lease
                .db
                .prepare(&format!("SELECT aid,status FROM {queue} ORDER BY aid"))
                .unwrap()
                .query_map([], |row| {
                    Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
                })
                .unwrap()
                .collect::<rusqlite::Result<Vec<_>>>()
                .unwrap();
            assert_eq!(rows, [(3, "pending".to_string())]);
        }
    }

    #[test]
    fn not_modified_needs_a_current_witness_for_saved_capture_errors_only() {
        for mode in [Mode::Regular, Mode::Pve] {
            let db = Connection::open_in_memory().unwrap();
            let v = CUTOFF + 1000;
            db.execute_batch(&format!("
                ATTACH ':memory:' AS progression_sync;
                CREATE TABLE players(aid INTEGER PRIMARY KEY, profile_updated_at INTEGER);
                CREATE TABLE mode_players(mode TEXT, aid INTEGER, profile_updated_at INTEGER, PRIMARY KEY(mode,aid));
                CREATE TABLE excluded_players(aid INTEGER PRIMARY KEY);
                CREATE TABLE progression_sync.progression_snapshots(mode TEXT, cycle_id TEXT, aid INTEGER, profile_updated_at INTEGER);
                INSERT INTO players VALUES(1,{v}),(2,{v}),(3,{v}),(4,{v});
                INSERT INTO mode_players VALUES ('pve',1,{v}),('pve',2,{v}),('pve',3,{v}),('pve',4,{v}),('arena',2,{v}+1);
                INSERT INTO progression_sync.progression_snapshots
                SELECT '{}','persistent',aid,{v}+1 FROM players;", mode.as_str()
            )).unwrap();
            let mut lease = Lease::get_mode(db, now_ms(), mode).unwrap();
            let queue = format!("{}_profile_sync_queue", mode.as_str());
            for (aid, status, error) in [
                (1, "error", Some(CAPTURE_FAILURE)),
                (2, "error", Some(CURRENT_PUBLICATION_UNCONFIRMED)),
                (3, "error", Some("unknown")),
                (4, "completed", None),
            ] {
                lease.db.execute(&format!(
                    "INSERT INTO {queue}(aid,feed_updated_at,status,error,updated_at) VALUES(?1,?2,?3,?4,0)"
                ),params![aid,v+1,status,error]).unwrap();
            }
            let reconcile = |lease: &mut Lease| {
                apply(
                    lease,
                    Feed {
                        validators: Validators::default(),
                        body: None,
                    },
                    now_ms(),
                    true,
                )
                .unwrap();
                let mut query = lease
                    .db
                    .prepare(&format!("SELECT status FROM {queue} ORDER BY aid"))
                    .unwrap();
                query
                    .query_map([], |r| r.get::<_, String>(0))
                    .unwrap()
                    .collect::<rusqlite::Result<Vec<_>>>()
                    .unwrap()
            };
            assert_eq!(
                reconcile(&mut lease),
                ["error", "error", "completed", "completed"]
            );
            lease.db.execute_batch("UPDATE players SET profile_updated_at=profile_updated_at+1 WHERE aid IN (1,2);
                UPDATE mode_players SET profile_updated_at=profile_updated_at+1 WHERE mode='pve' AND aid IN (1,2);").unwrap();
            assert_eq!(
                reconcile(&mut lease),
                ["completed", "completed", "completed", "completed"]
            );
        }
    }

    #[tokio::test]
    async fn feed_network_validates_304_and_handles_complete_or_interrupted_stream() {
        let _ = tarkov_xp_reference::client().unwrap();
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let headers = Validators {
            etag: Some("\"fixture\"".into()),
            last_modified: Some("yesterday".into()),
        };
        let (url, server) = upstream("HTTP/1.1 304 Not Modified\r\nConnection: close\r\n\r\n");
        assert!(
            download(&client, &url, &headers, 900_001)
                .await
                .unwrap()
                .body
                .is_none()
        );
        let request = server.join().unwrap();
        assert!(request.contains("/pve/updated.json?v=1"));
        assert!(request.contains("if-none-match: \"fixture\"\r\n"));
        assert!(!request.contains("if-modified-since:"));
        let (url, server) = upstream("HTTP/1.1 304 Not Modified\r\nConnection: close\r\n\r\n");
        assert!(
            download(&client, &url, &Validators::default(), 900_001)
                .await
                .is_err()
        );
        server.join().unwrap();

        let (url, server) = upstream(
            "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nETag: example\r\nConnection: close\r\n\r\n{}",
        );
        let mut result = download(&client, &url, &Validators::default(), 900_001)
            .await
            .unwrap();
        assert_eq!(result.validators.etag.as_deref(), Some("example"));
        let owned_spool = result.body.as_ref().unwrap().1.as_ref().unwrap().0.clone();
        assert!(owned_spool.is_file());
        let mut body = String::new();
        result
            .body
            .as_mut()
            .unwrap()
            .0
            .read_to_string(&mut body)
            .unwrap();
        assert_eq!(body, "{}");
        drop(result);
        assert!(!owned_spool.exists());
        server.join().unwrap();

        let (url, server) =
            upstream("HTTP/1.1 200 OK\r\nContent-Length: 50\r\nConnection: close\r\n\r\n{}");
        assert!(
            download(&client, &url, &Validators::default(), 900_001)
                .await
                .is_err()
        );
        server.join().unwrap();
    }
}
