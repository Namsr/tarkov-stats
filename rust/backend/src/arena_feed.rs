use crate::{
    arena_normalized_writer::LeaseLost,
    arena_queue::{Lease, Settings},
    arena_wire::PARSER_VERSION,
    now_ms,
    pve_feed::{self, Feed, Validators},
    tarkov_profile_parser,
    tracked_pve_http::Source,
};
use rusqlite::{Connection, OpenFlags, OptionalExtension, TransactionBehavior, params};
use serde::Serialize;
use serde_json::Value;
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    env,
    error::Error,
    path::Path,
    time::Duration,
};
use tokio::time::{self, Instant};
type AnyResult<T> = Result<T, Box<dyn Error>>;
pub(crate) const URL: &str = "https://players.tarkov.dev/arena/updated.json";
const POLICY: &str = "tracked-versions-v2";
const DAY: i64 = 86_400_000;
const MOSCOW: i64 = 10_800_000;
const MAX_SAFE: f64 = 9_007_199_254_740_991.0;
const SCHEMA:&str="
CREATE TABLE IF NOT EXISTS arena_profile_sync_queue (
  aid INTEGER PRIMARY KEY,feed_updated_at INTEGER NOT NULL,schema_version INTEGER NOT NULL DEFAULT 0,
  status TEXT NOT NULL CHECK(status IN ('pending','completed','not_found','stale','error')),
  attempts INTEGER NOT NULL DEFAULT 0,http_status INTEGER,error TEXT,last_run_id TEXT,updated_at INTEGER NOT NULL);
CREATE INDEX IF NOT EXISTS idx_arena_profile_sync_queue_status ON arena_profile_sync_queue(status,aid);
CREATE TABLE IF NOT EXISTS arena_profile_sync_meta(key TEXT PRIMARY KEY,value TEXT NOT NULL);";
const UPSERT:&str="INSERT INTO arena_profile_sync_queue(aid,feed_updated_at,schema_version,status,updated_at)
VALUES(?1,?2,?3,'pending',?4) ON CONFLICT(aid) DO UPDATE
SET feed_updated_at=CASE WHEN excluded.feed_updated_at>feed_updated_at OR excluded.schema_version>schema_version
    THEN excluded.feed_updated_at ELSE feed_updated_at END,
  schema_version=MAX(schema_version,excluded.schema_version),status='pending',attempts=0,
  http_status=NULL,error=NULL,last_run_id=NULL,updated_at=excluded.updated_at
WHERE schema_version<=excluded.schema_version AND
  (excluded.feed_updated_at>feed_updated_at OR excluded.schema_version>schema_version
   OR(status IN ('completed','stale') AND (?5<feed_updated_at OR ?6<schema_version)))";
const COMPLETE:&str="UPDATE arena_profile_sync_queue SET status='completed',error=NULL,http_status=NULL,updated_at=?1
 WHERE (status<>'completed' OR error IS NOT NULL)
 AND EXISTS(SELECT 1 FROM arena_mode_stats p WHERE p.aid=arena_profile_sync_queue.aid GROUP BY p.aid
 HAVING COUNT(DISTINCT p.arena_mode)=6 AND SUM(p.arena_mode='overall')=1
   AND MIN(p.upstream_version)>=arena_profile_sync_queue.feed_updated_at
   AND MIN(p.parser_version)>=arena_profile_sync_queue.schema_version)";
#[derive(Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Summary {
    arena_players: usize,
    source_entries: usize,
    invalid_entries: usize,
    tracked_in_feed: usize,
    unknown_in_feed: usize,
    eligible: usize,
    new_profiles: usize,
    updated_profiles: usize,
    index_profiles: usize,
    deferred_old_parser: usize,
    queued_versions: usize,
    queued_new_profiles: usize,
    queued_updated_profiles: usize,
    upgraded_legacy_tasks: usize,
    requeued_unverified_not_found: usize,
    max_feed_updated_at: i64,
    polled_at: i64,
    feed_not_modified: bool,
    feed_http_status: u16,
    feed_error: Option<&'static str>,
}
type Snapshot = (i64, i64);
type Pending = BTreeMap<i64, (i64, bool)>;
fn stored(db: &Connection) -> rusqlite::Result<HashMap<i64, Snapshot>> {
    let mut q = db.prepare(
        "SELECT aid,MIN(upstream_version),MIN(parser_version) FROM arena_mode_stats
      GROUP BY aid HAVING COUNT(DISTINCT arena_mode)=6 AND SUM(arena_mode='overall')=1",
    )?;
    q.query_map([], |r| Ok((r.get(0)?, (r.get(1)?, r.get(2)?))))?
        .collect()
}
fn excluded(db: &Connection) -> rusqlite::Result<HashSet<i64>> {
    let mut q = db.prepare("SELECT aid FROM excluded_players")?;
    q.query_map([], |r| r.get(0))?.collect()
}
pub(crate) fn init(path: &Path) -> AnyResult<()> {
    let db = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    db.busy_timeout(Duration::from_millis(250))?;
    db.prepare("SELECT aid,mode,profile_updated_at,fetched_at,stats_json,achievements FROM mode_players LIMIT 0")?;
    db.prepare("SELECT aid,mode FROM arena_player_index LIMIT 0")?;
    db.prepare(
        "SELECT aid,arena_mode,upstream_version,parser_version FROM arena_mode_stats LIMIT 0",
    )?;
    let has_column:bool=db.query_row("SELECT EXISTS(SELECT 1 FROM pragma_table_info('arena_profile_sync_queue') WHERE name='schema_version')",[],|r|r.get(0))?;
    let legacy:bool=db.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='arena_profile_sync_queue' AND type='table')",[],|r|r.get(0))?;
    db.execute_batch(SCHEMA)?;
    if legacy && !has_column {
        // Recheck under a write lock to avoid racing a second initial initializer.
        db.execute_batch("BEGIN IMMEDIATE")?;
        let schema:bool=db.query_row("SELECT EXISTS(SELECT 1 FROM pragma_table_info('arena_profile_sync_queue') WHERE name='schema_version')",[],|r|r.get(0))?;
        if !schema {
            db.execute("ALTER TABLE arena_profile_sync_queue ADD COLUMN schema_version INTEGER NOT NULL DEFAULT 0",[])?;
        }
        db.execute_batch("COMMIT")?;
    }
    Ok(())
}
pub(crate) fn get(db: &Connection, key: &str) -> rusqlite::Result<Option<String>> {
    db.query_row(
        "SELECT value FROM arena_profile_sync_meta WHERE key=?1",
        [key],
        |r| r.get(0),
    )
    .optional()
}
pub(crate) fn set(db: &Connection, key: &str, value: &str) -> rusqlite::Result<()> {
    db.execute("INSERT INTO arena_profile_sync_meta VALUES(?1,?2) ON CONFLICT(key) DO UPDATE SET value=excluded.value",params![key,value])?;
    Ok(())
}
fn positive(v: &Value) -> Option<i64> {
    tarkov_profile_parser::number(v)
        .filter(|n| n.fract() == 0.0 && (1.0..=MAX_SAFE).contains(n))
        .map(|n| n as i64)
}
fn read_feed(
    doc: &mut Feed,
    known: &HashMap<i64, Snapshot>,
    blocked: &HashSet<i64>,
    started: i64,
) -> AnyResult<(Summary, Pending)> {
    let mut output = Summary::default();
    let mut pending = Pending::new();
    let Some(input) = doc.read() else {
        output.feed_http_status = 304;
        output.feed_not_modified = true;
        return Ok((output, pending));
    };
    pve_feed::feed_entries(input, |key, raw| {
        let value: Value = serde_json::from_str(raw.get()).map_err(|_| "invalid timestamp")?;
        if !matches!(value, Value::String(_) | Value::Number(_)) {
            return Err("unsupported timestamp");
        }
        output.source_entries += 1;
        let (Some(aid), Some(version)) = (
            positive(&Value::String(key)),
            tarkov_profile_parser::profile_updated_at(&value),
        ) else {
            output.invalid_entries += 1;
            return Ok(());
        };
        output.max_feed_updated_at = output.max_feed_updated_at.max(version);
        if blocked.contains(&aid) {
            return Ok(());
        }
        let old = known.get(&aid);
        if old.is_some() {
            output.tracked_in_feed += 1;
        } else {
            output.unknown_in_feed += 1;
        }
        if version > started
            || match old {
                Some((at, parser)) => *parser >= PARSER_VERSION && version <= *at,
                None => version < started - DAY,
            }
        {
            return Ok(());
        }
        output.eligible += 1;
        let new = old.is_none();
        if new {
            output.new_profiles += 1;
        } else {
            output.updated_profiles += 1;
        }
        let slot = pending.entry(aid).or_insert((version, new));
        if version > slot.0 {
            *slot = (version, new);
        }
        Ok(())
    })
    .map_err(|e| {
        format!(
            "invalid Arena feed at line {} column {}",
            e.line(),
            e.column()
        )
    })?;
    output.feed_http_status = 200;
    Ok((output, pending))
}
pub(crate) enum SourceMode {
    Public,
    Stdin,
    IndexOnly,
}
async fn load_public(
    config: &Settings,
    lease: &Lease,
    started: i64,
    until: Instant,
) -> AnyResult<Option<Feed>> {
    let source = Source::connect().ok_or("public Arena feed source unavailable")?;
    let validators = if get(&lease.db, "feed_source_url")?.as_deref() == Some(URL)
        && get(&lease.db, "feed_policy")?.as_deref() == Some(POLICY)
    {
        Validators {
            etag: get(&lease.db, "feed_etag")?.filter(|v| !v.is_empty()),
            last_modified: get(&lease.db, "feed_last_modified")?.filter(|v| !v.is_empty()),
        }
    } else {
        Validators::default()
    };
    let endpoint = source.arena_feed_url();
    for attempt in 1..=config.attempts {
        let remaining = until.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Ok(None);
        }
        lease.heartbeat()?;
        let error = match time::timeout(
            remaining.min(config.timeout),
            pve_feed::download(&source.client, &endpoint, &validators, started),
        )
        .await
        {
            Ok(Ok(doc)) => return Ok(Some(doc)),
            Ok(Err(error)) => error,
            Err(_) => Box::from("Arena feed timed out"),
        };
        let remaining = until.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Ok(None);
        }
        if attempt == config.attempts || !pve_feed::retryable(error.as_ref()) {
            return Err(error);
        }
        let wait = Duration::from_millis((1000u64 << (attempt - 1)).min(30_000));
        if wait >= remaining {
            return Ok(None);
        }
        time::sleep(wait).await;
    }
    unreachable!("Arena feed attempt count is positive")
}
fn apply(
    lease: &mut Lease,
    mode: SourceMode,
    mut document: Option<Feed>,
    started: i64,
    until: Instant,
) -> AnyResult<Option<Summary>> {
    let old = stored(&lease.db)?;
    let blocked = excluded(&lease.db)?;
    let (mut report, mut pending) = match document.as_mut() {
        Some(doc) => match read_feed(doc, &old, &blocked, started) {
            Ok(plan) => plan,
            Err(error) if matches!(mode, SourceMode::Stdin) => return Err(error),
            Err(_) => {
                document = None;
                (
                    Summary {
                        feed_error: Some("Arena feed malformed"),
                        ..Summary::default()
                    },
                    BTreeMap::new(),
                )
            }
        },
        None => (
            Summary {
                feed_error: (!matches!(mode, SourceMode::IndexOnly))
                    .then_some("Arena feed unavailable"),
                ..Summary::default()
            },
            BTreeMap::new(),
        ),
    };
    report.arena_players = old.len();
    if Instant::now() >= until {
        return Ok(None);
    }
    let tx = lease
        .db
        .transaction_with_behavior(TransactionBehavior::Immediate)?;
    let at = now_ms();
    if tx.execute(
        "UPDATE arena_profile_sync_lease SET heartbeat_at=?1 WHERE id=1 AND owner=?2 AND heartbeat_at BETWEEN ?3 AND ?1",
        params![at, lease.owner, at-lease.age],
    )? != 1
    {
        return Err(LeaseLost.into());
    }
    let actual = stored(&tx)?;
    let blocked = excluded(&tx)?;
    let mut index = tx.prepare("SELECT aid FROM arena_player_index WHERE mode='arena'")?;
    let mut rows = index.query([])?;
    while let Some(row) = rows.next()? {
        let aid: i64 = row.get(0)?;
        if aid <= 0 || aid > 9_007_199_254_740_991 || blocked.contains(&aid) {
            continue;
        }
        let (at, parser) = actual.get(&aid).copied().unwrap_or_default();
        if actual.contains_key(&aid) && parser < PARSER_VERSION {
            report.deferred_old_parser += 1;
        } else if at <= 0
            && let std::collections::btree_map::Entry::Vacant(slot) = pending.entry(aid)
        {
            slot.insert((1, true));
            report.index_profiles += 1;
        }
    }
    drop(rows);
    drop(index);
    report.upgraded_legacy_tasks = tx.execute(
        "UPDATE arena_profile_sync_queue SET schema_version=?1,last_run_id=NULL
      WHERE status IN ('pending','error') AND schema_version<?1",
        [PARSER_VERSION],
    )?;
    if get(&tx, "verified_not_found_v1")?.as_deref() != Some("1") {
        report.requeued_unverified_not_found = tx.execute(
            "UPDATE arena_profile_sync_queue SET status='pending',attempts=0,
          http_status=NULL,error=NULL,last_run_id=NULL,updated_at=?1 WHERE status='not_found'",
            [at],
        )?;
        set(&tx, "verified_not_found_v1", "1")?;
    }
    let mut upsert = tx.prepare(UPSERT)?;
    for (aid, (version, new)) in pending {
        if blocked.contains(&aid) {
            continue;
        }
        let (snapshot, parser) = actual.get(&aid).copied().unwrap_or_default();
        if snapshot >= version && parser >= PARSER_VERSION {
            continue;
        }
        let n = upsert.execute(params![aid, version, PARSER_VERSION, at, snapshot, parser])?;
        report.queued_versions += n;
        if new {
            report.queued_new_profiles += n;
        } else {
            report.queued_updated_profiles += n;
        }
    }
    drop(upsert);
    tx.execute(
        "DELETE FROM arena_profile_sync_queue WHERE aid IN(SELECT aid FROM excluded_players)",
        [],
    )?;
    tx.execute(COMPLETE, [at])?;
    let day = (at + MOSCOW).div_euclid(DAY) * DAY - MOSCOW;
    tx.execute("UPDATE arena_profile_sync_queue SET status='pending',schema_version=MAX(schema_version,?1),last_run_id=NULL
      WHERE status='stale' AND updated_at<?2",params![PARSER_VERSION,day])?;
    let old_watermark = get(&tx, "feed_watermark")?
        .and_then(|v| v.parse::<i64>().ok())
        .unwrap_or(0);
    if report.feed_not_modified {
        report.max_feed_updated_at = old_watermark;
    }
    if report.max_feed_updated_at > 0 {
        set(
            &tx,
            "feed_watermark",
            &old_watermark.max(report.max_feed_updated_at).to_string(),
        )?;
    }
    report.polled_at = at;
    set(&tx, "last_poll_at", &at.to_string())?;
    set(
        &tx,
        "last_feed_max_updated_at",
        &report.max_feed_updated_at.to_string(),
    )?;
    set(
        &tx,
        "last_feed_http_status",
        &report.feed_http_status.to_string(),
    )?;
    if let Some(doc) = document {
        if matches!(mode, SourceMode::Public) {
            set(&tx, "feed_source_url", URL)?;
            set(&tx, "feed_policy", POLICY)?;
        }
        if !report.feed_not_modified {
            for (key, value) in [
                ("feed_etag", doc.validators.etag),
                ("feed_last_modified", doc.validators.last_modified),
            ] {
                if let Some(value) = value {
                    set(&tx, key, &value)?;
                } else {
                    tx.execute("DELETE FROM arena_profile_sync_meta WHERE key=?1", [key])?;
                }
            }
        }
    }
    tx.commit()?;
    Ok(Some(report))
}
async fn work(path: &Path, mode: SourceMode) -> AnyResult<Option<Summary>> {
    let started = now_ms();
    let config = Settings::load(path.to_owned())?;
    if config.budget.is_zero() {
        return Ok(None);
    }
    let until = Instant::now() + config.budget;
    init(path)?;
    let mut lease = Lease::take(&config)?;
    poll_held(&config, &mut lease, mode, started, until).await
}
pub(crate) async fn poll_held(
    config: &Settings,
    lease: &mut Lease,
    mode: SourceMode,
    started: i64,
    until: Instant,
) -> AnyResult<Option<Summary>> {
    let document = match mode {
        SourceMode::Public => match load_public(config, lease, started, until).await {
            Ok(Some(doc)) => Some(doc),
            Ok(None) => return Ok(None),
            Err(error) if error.is::<LeaseLost>() => return Err(error),
            Err(_) => None,
        },
        SourceMode::Stdin => Some(pve_feed::spool_input(&mut std::io::stdin().lock())?),
        SourceMode::IndexOnly => None,
    };
    apply(lease, mode, document, started, until)
}
pub(crate) fn run() -> i32 {
    let args: Vec<_> = env::args_os().skip(2).collect();
    let (path, mode) = match args.as_slice() {
        [path] => (path, SourceMode::Public),
        [path, flag] if flag == "--from-stdin" => (path, SourceMode::Stdin),
        [path, flag] if flag == "--index-only" => (path, SourceMode::IndexOnly),
        _ => {
            eprintln!(
                "usage: tarkov-backend reconcile-arena-profile-feed PLAYERS [--from-stdin|--index-only]"
            );
            return 2;
        }
    };
    let result = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|error| Box::new(error) as Box<dyn Error>)
        .and_then(|runtime| runtime.block_on(work(Path::new(path), mode)));
    match result {
        Ok(Some(summary)) => {
            crate::log_json(
                &serde_json::to_value(summary).expect("serializable Arena feed summary"),
            );
            0
        }
        Ok(None) => {
            crate::log_json(&serde_json::json!({"stopped":true,"stopReason":"max_run_ms"}));
            0
        }
        Err(error) => {
            eprintln!("Arena profile feed failed: {error}");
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
mod stored_tests {
    use super::*;
    #[test]
    fn feed_gate_does_not_skip_an_incomplete_version() {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch("CREATE TABLE arena_mode_stats(aid INTEGER,arena_mode TEXT,upstream_version INTEGER,parser_version INTEGER);").unwrap();
        for mode in [
            "overall",
            "teamFight",
            "lastHero",
            "checkpoint",
            "blastGang",
            "shootOutDuo",
        ] {
            db.execute(
                "INSERT INTO arena_mode_stats VALUES(1,?1,?2,?3)",
                params![
                    mode,
                    if mode == "lastHero" { 10 } else { 20 },
                    PARSER_VERSION
                ],
            )
            .unwrap();
        }
        let known = stored(&db).unwrap();
        assert_eq!(known[&1], (10, PARSER_VERSION));
        db.execute(
            "UPDATE arena_mode_stats SET upstream_version=20 WHERE aid=1",
            [],
        )
        .unwrap();
        assert_eq!(stored(&db).unwrap()[&1], (20, PARSER_VERSION));
    }
}
