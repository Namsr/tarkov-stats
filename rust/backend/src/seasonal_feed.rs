use crate::{
    now_ms,
    pve_feed::{self, Feed, Validators},
    seasonal_operator::Cycle,
    seasonal_queue::{Lease, Settings},
    tarkov_profile_parser,
    tracked_pve_http::{self, Source},
};
use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;
use serde_json::Value;
use std::{
    collections::{HashMap, HashSet},
    env,
    error::Error,
    path::Path,
    time::Duration,
};
use tokio::time::{self, Instant};

type Result<T> = std::result::Result<T, Box<dyn Error>>;
const DAY: i64 = 86_400_000;
const POLICY: &str = "tracked-versions-v2";
const UNTAR: &str = "untar-control-s2";
fn policy(cycle: &str) -> &'static str {
    if cycle == UNTAR {
        "untar-feed-only-v1"
    } else {
        POLICY
    }
}
// With no index fallback, even a delayed first update is the only evidence
// that an account participated in this season.
fn discovery_start(cycle: &str, first: i64, started: i64) -> i64 {
    if cycle == UNTAR {
        first.max(crate::seasonal_probe::UNTAR_START)
    } else {
        first.max(started - DAY)
    }
}

#[test]
fn delayed_untar_discovery_keeps_the_wipe_boundary() {
    let first = crate::seasonal_probe::UNTAR_START;
    let poll = first + 3 * DAY;
    assert_eq!(discovery_start(UNTAR, first - DAY, poll), first);
    assert_eq!(discovery_start(UNTAR, first, poll), first);
    assert_eq!(discovery_start(UNTAR, first + DAY, poll), first + DAY);
    assert_eq!(discovery_start("other", first, poll), poll - DAY);
}
#[derive(Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Summary {
    source_entries: usize,
    invalid_entries: usize,
    excluded: usize,
    queued_versions: usize,
    pre_cycle_ignored: usize,
    old_unknown_ignored: usize,
    up_to_date: usize,
    max_feed_updated_at: i64,
    polled_at: i64,
    feed_not_modified: bool,
    feed_http_status: u16,
    index_entries: i64,
    indexed_missing_queued: usize,
}
pub(crate) fn get(db: &Connection, cycle: &str, key: &str) -> rusqlite::Result<Option<String>> {
    db.query_row(
        "SELECT value FROM seasonal_profile_sync_meta WHERE cycle_id=?1 AND key=?2",
        params![cycle, key],
        |r| r.get(0),
    )
    .optional()
}
pub(crate) fn set(db: &Connection, cycle: &str, key: &str, value: &str) -> rusqlite::Result<()> {
    db.execute(
        "INSERT INTO seasonal_profile_sync_meta(cycle_id,key,value) VALUES(?1,?2,?3)
       ON CONFLICT(cycle_id,key) DO UPDATE SET value=excluded.value",
        params![cycle, key, value],
    )?;
    Ok(())
}
async fn public(
    settings: &Settings,
    cycle: &Cycle,
    lease: &Lease,
    started: i64,
    until: Instant,
) -> Result<Option<Feed>> {
    let source = Source::connect().ok_or("Seasonal public feed unavailable")?;
    let canonical = cycle.feed_url();
    let validators = if get(&lease.db, cycle.id(), "feed_source_url")?.as_deref()
        == Some(canonical.as_str())
        && get(&lease.db, cycle.id(), "feed_policy")?.as_deref() == Some(policy(cycle.id()))
    {
        Validators {
            etag: get(&lease.db, cycle.id(), "feed_etag")?.filter(|v| !v.is_empty()),
            last_modified: get(&lease.db, cycle.id(), "feed_last_modified")?
                .filter(|v| !v.is_empty()),
        }
    } else {
        Validators::default()
    };
    let endpoint = source.seasonal_profile_url(canonical.clone());
    // At 12 KiB per part the complete feed can exceed the single-request timeout.
    // The range downloader bounds each part and retries independently.
    let feed_timeout = if crate::night_ranges::untar(&endpoint) {
        Duration::from_secs(180)
    } else {
        settings.timeout
    };
    for attempt in 1..=settings.attempts {
        let remaining = until.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Ok(None);
        }
        lease.beat()?;
        let error = match time::timeout(
            remaining.min(feed_timeout),
            pve_feed::download(&source.client, &endpoint, &validators, started),
        )
        .await
        {
            Ok(Ok(doc)) => return Ok(Some(doc)),
            Ok(Err(err)) => err,
            Err(_) => Box::from("Seasonal feed timed out"),
        };
        if !pve_feed::retryable(error.as_ref()) || attempt == settings.attempts {
            return if Instant::now() >= until {
                Ok(None)
            } else {
                Err(error)
            };
        }
        let at = Instant::now() + Duration::from_millis((1000u64 << (attempt - 1)).min(30_000));
        if at >= until {
            return Ok(None);
        }
        time::sleep_until(at).await;
    }
    unreachable!("validated nonzero attempt count")
}
const SQL_ADMIT: &str = "INSERT OR IGNORE INTO seasonal_profile_sync_queue
 (cycle_id,aid,feed_updated_at,status,attempts,updated_at)
 SELECT ?1,?2,?3,'pending',0,?4 WHERE
 NOT EXISTS(SELECT 1 FROM excluded_players WHERE aid=?2)
 AND NOT EXISTS(SELECT 1 FROM progression_snapshots WHERE mode='seasonal'
   AND cycle_id=?1 AND aid=?2 AND profile_updated_at>=?3)";
fn apply(
    lease: &mut Lease,
    cycle: &Cycle,
    mut feed: Feed,
    live: bool,
    started: i64,
    until: Instant,
) -> Result<Option<Summary>> {
    let first = if cycle.id() == UNTAR {
        cycle.starts_at().max(crate::seasonal_probe::UNTAR_START)
    } else {
        cycle.starts_at()
    };
    let mut counters = Summary::default();
    let mut plan = Vec::new();
    let mut at_boundary = Vec::new();
    let mut has_cycle_version = false;
    if let Some(input) = feed.read() {
        let snapshots = {
            let mut q = lease.db.prepare(
                "SELECT aid,MAX(profile_updated_at) FROM progression_snapshots
               WHERE mode='seasonal' AND cycle_id=?1 GROUP BY aid",
            )?;
            q.query_map([cycle.id()], |r| {
                Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?))
            })?
            .collect::<rusqlite::Result<HashMap<_, _>>>()?
        };
        let blocked = {
            let mut q = lease.db.prepare("SELECT aid FROM excluded_players")?;
            q.query_map([], |r| r.get::<_, i64>(0))?
                .collect::<rusqlite::Result<HashSet<_>>>()?
        };
        let parsed = pve_feed::feed_entries(input, |key, raw| {
            counters.source_entries += 1;
            if counters.source_entries.is_multiple_of(1024) && Instant::now() >= until {
                return Err("Seasonal feed ran out of time");
            }
            let aid = tarkov_profile_parser::number(&Value::String(key))
                .filter(|n| n.fract() == 0.0 && (1.0..=9_007_199_254_740_991.0).contains(n))
                .map(|n| n as i64);
            let raw = serde_json::from_str::<Value>(raw.get()).map_err(|_| "invalid timestamp")?;
            if !raw.is_number() && !raw.is_string() {
                return Err("expected numeric timestamp");
            }
            let version = tarkov_profile_parser::profile_updated_at(&raw);
            let (Some(aid), Some(version)) = (aid, version) else {
                counters.invalid_entries += 1;
                return Ok(());
            };
            counters.max_feed_updated_at = counters.max_feed_updated_at.max(version);
            if version < first || version > started {
                counters.pre_cycle_ignored += 1;
                return Ok(());
            }
            has_cycle_version = true;
            if blocked.contains(&aid) {
                counters.excluded += 1;
                return Ok(());
            }
            if cycle.id() == UNTAR && version == first {
                at_boundary.push(aid);
            }
            if let Some(saved) = snapshots.get(&aid) {
                if *saved >= version {
                    counters.up_to_date += 1;
                    return Ok(());
                }
            } else if version < discovery_start(cycle.id(), first, started) {
                counters.old_unknown_ignored += 1;
                return Ok(());
            }
            plan.push((aid, version));
            Ok(())
        });
        if Instant::now() >= until {
            return Ok(None);
        }
        parsed.map_err(|err| format!("malformed Seasonal feed: {err}"))?;
        counters.feed_http_status = 200;
    } else {
        counters.feed_not_modified = true;
        counters.feed_http_status = 304;
    }
    lease.beat()?;
    let (now, day) = {
        let now = now_ms();
        (now, (now + 10_800_000).div_euclid(DAY) * DAY - 10_800_000)
    };
    // The writer is taken after complete parsing. The transaction rechecks
    // live tombstones and any direct refresh that raced against parsing.
    let cycle_id = lease.cycle.clone();
    let tx = lease.transaction()?;
    let mut stmt = tx.prepare(SQL_ADMIT)?;
    for (index, (aid, version)) in plan.into_iter().enumerate() {
        if index.is_multiple_of(1024) && Instant::now() >= until {
            return Ok(None);
        }
        counters.queued_versions += stmt.execute(params![cycle_id, aid, version, now])?;
    }
    drop(stmt);
    let prior = get(&tx, &cycle_id, "feed_watermark")?
        .and_then(|x| x.parse::<i64>().ok())
        .unwrap_or(0);
    if counters.feed_not_modified {
        counters.max_feed_updated_at = prior;
    }
    let watermark = if counters.max_feed_updated_at > 0 {
        counters.max_feed_updated_at
    } else {
        prior
    };
    counters.polled_at = now;
    for (key, value) in [
        (
            "feed_watermark",
            if watermark > 0 {
                watermark.to_string()
            } else {
                String::new()
            },
        ),
        ("last_poll_at", now.to_string()),
        (
            "last_feed_max_updated_at",
            counters.max_feed_updated_at.to_string(),
        ),
        (
            "last_feed_http_status",
            counters.feed_http_status.to_string(),
        ),
    ] {
        set(&tx, &cycle_id, key, &value)?;
    }
    if live {
        set(&tx, &cycle_id, "feed_source_url", cycle.feed_url().as_str())?;
        if cycle_id == UNTAR
            && get(&tx, &cycle_id, "feed_policy")?.as_deref() != Some(policy(UNTAR))
        {
            if !has_cycle_version {
                return Err("UNTAR migration requires a current full feed".into());
            }
            retire_placeholders(&tx, first, &at_boundary)?;
        }
        set(&tx, &cycle_id, "feed_policy", policy(&cycle_id))?;
        if !counters.feed_not_modified {
            for (key, value) in [
                ("feed_etag", feed.validators.etag),
                ("feed_last_modified", feed.validators.last_modified),
            ] {
                if let Some(value) = value {
                    set(&tx, &cycle_id, key, &value)?;
                } else {
                    tx.execute(
                        "DELETE FROM seasonal_profile_sync_meta WHERE cycle_id=?1 AND key=?2",
                        params![cycle_id, key],
                    )?;
                }
            }
        }
    }
    tx.execute(
        "UPDATE seasonal_profile_sync_queue SET status='pending',last_run_id=NULL
        WHERE cycle_id=?1 AND status='superseded' AND http_status=409 AND updated_at<?2",
        params![cycle_id, day],
    )?;
    counters.index_entries = tx.query_row(
        "SELECT COUNT(*) FROM seasonal_player_index WHERE cycle_id=?1",
        [&cycle_id],
        |r| r.get(0),
    )?;
    // The nickname directory spans wipes. Only updated.json establishes a version for UNTAR.
    if cycle_id != UNTAR {
        counters.indexed_missing_queued = tx.execute(
            "INSERT OR IGNORE INTO seasonal_profile_sync_queue(cycle_id,aid,feed_updated_at,status,attempts,updated_at)
            SELECT i.cycle_id,i.aid,?2,'pending',0,?3 FROM seasonal_player_index i WHERE i.cycle_id=?1
            AND NOT EXISTS(SELECT 1 FROM excluded_players e WHERE e.aid=i.aid)
            AND NOT EXISTS(SELECT 1 FROM progression_snapshots p WHERE p.mode='seasonal' AND p.cycle_id=i.cycle_id AND p.aid=i.aid)",
            params![cycle_id,first,now],
        )?;
    }
    remove_excluded(&tx, &cycle_id)?;
    if Instant::now() >= until {
        return Ok(None);
    }
    tx.commit()?;
    Ok(Some(counters))
}
// The old index fallback used the cycle start as a synthetic version. Preserve
// actual updates at that exact millisecond and all completed work.
fn retire_placeholders(db: &Connection, first: i64, confirmed: &[i64]) -> Result<usize> {
    Ok(db.execute(
        "UPDATE seasonal_profile_sync_queue SET status='superseded',http_status=NULL,error=NULL
         WHERE cycle_id=?1 AND feed_updated_at=?2 AND status IN ('pending','error')
         AND aid NOT IN (SELECT value FROM json_each(?3))",
        params![UNTAR, first, serde_json::to_string(confirmed)?],
    )?)
}

#[test]
fn untar_retires_only_unconfirmed_index_jobs() {
    let db = Connection::open_in_memory().unwrap();
    db.execute_batch("CREATE TABLE seasonal_profile_sync_queue(cycle_id,aid,feed_updated_at,status,http_status,error);
        INSERT INTO seasonal_profile_sync_queue VALUES
        ('untar-control-s2',1,100,'pending',NULL,NULL),
        ('untar-control-s2',2,100,'error',502,'invalid'),
        ('untar-control-s2',3,100,'pending',NULL,NULL),
        ('untar-control-s2',4,101,'error',502,'fetch'),
        ('untar-control-s2',5,100,'completed',200,NULL),
        ('kord-breach-s1',6,100,'pending',NULL,NULL);").unwrap();
    assert_ne!(policy(UNTAR), POLICY);
    assert_eq!(retire_placeholders(&db, 100, &[3]).unwrap(), 2);
    assert_eq!(retire_placeholders(&db, 100, &[3]).unwrap(), 0);
    let ids: i64 = db
        .query_row(
            "SELECT SUM(aid) FROM seasonal_profile_sync_queue WHERE status='superseded'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(ids, 3);
}

fn remove_excluded(db: &Connection, cycle: &str) -> rusqlite::Result<usize> {
    db.execute(
        "DELETE FROM seasonal_profile_sync_queue WHERE cycle_id=?1 AND EXISTS(
         SELECT 1 FROM excluded_players e WHERE e.aid=seasonal_profile_sync_queue.aid)",
        [cycle],
    )
}

#[test]
fn seasonal_exclusions_preserve_archived_jobs() {
    let db = Connection::open_in_memory().unwrap();
    db.execute_batch(
        "CREATE TABLE excluded_players(aid);
        INSERT INTO excluded_players VALUES (1);
        CREATE TABLE seasonal_profile_sync_queue(cycle_id,aid);
        INSERT INTO seasonal_profile_sync_queue VALUES ('old',1),('new',1),('new',2);",
    )
    .unwrap();
    assert_eq!(remove_excluded(&db, "new").unwrap(), 1);
    assert_eq!(remove_excluded(&db, "old").unwrap(), 1);
}

pub(crate) async fn poll(
    settings: &Settings,
    cycle: &Cycle,
    lease: &mut Lease,
    started: i64,
    until: Instant,
) -> Result<Option<Summary>> {
    let Some(document) = public(settings, cycle, lease, started, until).await? else {
        return Ok(None);
    };
    apply(lease, cycle, document, true, started, until)
}
async fn work(path: &Path, stdin: bool) -> Result<Option<Summary>> {
    let started = now_ms();
    let settings = Settings::load(
        path.to_owned(),
        tracked_pve_http::configured_path(&["SQLITE_PATH"], "/data/players.db"),
    )?;
    if settings.budget.is_zero() {
        return Ok(None);
    }
    let until = Instant::now() + settings.budget;
    let cycle = Cycle::settings(started).ok_or("Seasonal JSON feed unavailable")?;
    let mut lease = Lease::take(&settings, cycle.id())?;
    if stdin {
        let doc = pve_feed::spool_input(&mut std::io::stdin().lock())?;
        apply(&mut lease, &cycle, doc, false, started, until)
    } else {
        poll(&settings, &cycle, &mut lease, started, until).await
    }
}
pub(crate) fn run() -> i32 {
    let args = env::args_os().skip(2).collect::<Vec<_>>();
    let (path, stdin) = match args.as_slice() {
        [path] => (Path::new(path), false),
        [path, flag] if flag == "--from-stdin" => (Path::new(path), true),
        _ => {
            eprintln!(
                "usage: tarkov-backend poll-seasonal-profile-feed PROGRESSION [--from-stdin]"
            );
            return 2;
        }
    };
    let out = (|| -> Result<Option<Summary>> {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?
            .block_on(work(path, stdin))
    })();
    match out {
        Ok(Some(summary)) => {
            crate::log_json(&serde_json::to_value(summary).expect("Seasonal feed summary"));
            0
        }
        Ok(None) => {
            crate::log_json(&serde_json::json!({"stopped":true,"stopReason":"max_run_ms"}));
            0
        }
        Err(e) => {
            eprintln!("Seasonal feed failed: {e}");
            1
        }
    }
}
