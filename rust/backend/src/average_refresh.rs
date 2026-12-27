//! Offline one-shot average computation, validation and publication.
use crate::{
    average_writer::{self, Batch, MAX_INPUT},
    leaderboard,
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{collections::BTreeMap, path::Path, process::Stdio, time::Duration};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

type Failure = Box<dyn std::error::Error>;
pub(super) const DEFAULT_BUDGET_MS: u64 = 120_000;
const HISTOGRAM_BINS: u64 = 36;
type Payloads = BTreeMap<String, Value>;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Reply {
    id: u64,
    #[serde(default, deserialize_with = "present_result")]
    result: Option<Value>,
    error: Option<String>,
}
fn present_result<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<Value>, D::Error> {
    Value::deserialize(d).map(Some)
}
async fn calculate(
    executable: &Path,
    source: &Path,
    scope: &str,
    started: i64,
    timeout: u64,
) -> Result<Payloads, Failure> {
    if !executable.is_file() || !source.is_file() {
        return Err("native average calculation requires existing worker and source files".into());
    }
    let (kind, mode, args, source_env) = if let Some(cycle) = scope.strip_prefix("seasonal:") {
        (
            "seasonal_publication",
            "seasonal",
            json!([cycle, started]),
            "PROGRESSION_SQLITE_PATH",
        )
    } else if scope == "arena" {
        ("arena_publication", "arena", json!([]), "SQLITE_PATH")
    } else {
        (
            "persistent_publication",
            scope,
            json!([HISTOGRAM_BINS, started]),
            "SQLITE_PATH",
        )
    };
    let mut result = worker_request(
        executable,
        source,
        source_env,
        json!({"kind":kind,"mode":mode,"args":args}),
        timeout,
        MAX_INPUT,
    )
    .await?;
    if kind == "seasonal_publication" {
        result = result
            .get_mut("payloads")
            .ok_or("invalid Seasonal average batch")?
            .take();
    }
    serde_json::from_value(result).map_err(|_| "invalid average variant payload collection".into())
}
pub(super) async fn worker_request(
    executable: &Path,
    source: &Path,
    source_env: &str,
    job: Value,
    timeout: u64,
    limit: u64,
) -> Result<Value, Failure> {
    if !executable.is_file() || !source.is_file() {
        return Err("native calculation requires existing worker and source files".into());
    }
    let request = json!({"id":1,"version":1,"args":[job]});
    let mut bytes = serde_json::to_vec(&request)?;
    bytes.push(b'\n');
    let job = async {
        let mut child = tokio::process::Command::new(std::path::absolute(executable)?)
            .env(source_env, std::path::absolute(source)?)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()?;
        let mut input = child
            .stdin
            .take()
            .ok_or("native worker input unavailable")?;
        input.write_all(&bytes).await?;
        input.shutdown().await?;
        drop(input);
        let mut raw = Vec::new();
        child
            .stdout
            .take()
            .ok_or("native worker output unavailable")?
            .take(limit + 1)
            .read_to_end(&mut raw)
            .await?;
        if raw.len() as u64 > limit {
            return Err("native worker response exceeded its output limit".into());
        }
        if !child.wait().await?.success() {
            return Err("native worker exited unsuccessfully".into());
        }
        if raw.last() != Some(&b'\n') {
            return Err("native worker reply was truncated".into());
        }
        let reply: Reply =
            serde_json::from_slice(&raw).map_err(|_| "invalid native worker reply")?;
        if reply.id != 1 || reply.error.is_some() {
            return Err("native worker did not produce the requested scope".into());
        }
        reply
            .result
            .ok_or_else(|| "native worker reply did not contain a result".into())
    };
    tokio::time::timeout(Duration::from_millis(timeout), job)
        .await
        .map_err(|_| "native worker timed out")?
}
// A stale environment must not reopen an enabled archive. Snapshot the registered
// identity before calculation, then lock it during the short destination commit.
type Identity = (i64, Option<i64>, Option<String>);

pub(super) struct SeasonalFence<'a> {
    source: &'a Path,
    cycle: &'a str,
    identity: Identity,
}

impl<'a> SeasonalFence<'a> {
    fn registered_identity(
        db: &rusqlite::Connection,
        cycle: &str,
        now: i64,
    ) -> Result<Option<Identity>, Failure> {
        use rusqlite::OptionalExtension;
        Ok(db
            .query_row(
                "SELECT s.starts_at,s.ends_at,s.upstream_contract FROM season_cycles s
             WHERE s.mode='seasonal' AND s.cycle_id=?1
             AND s.enabled=1 AND s.starts_at<=?2 AND (s.ends_at IS NULL OR s.ends_at>?2)
             AND NOT EXISTS(SELECT 1 FROM season_cycles next WHERE next.mode='seasonal'
                 AND next.enabled=1 AND next.cycle_id<>s.cycle_id
                 AND next.starts_at>=s.starts_at AND next.starts_at<=?2)",
                rusqlite::params![cycle, now],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?)
    }

    fn load(scope: &'a str, source: &'a Path, now: i64) -> Result<Option<Self>, Failure> {
        if matches!(scope, "regular" | "pve" | "arena") {
            return Ok(None);
        }
        let inactive = "unsupported average scope or inactive Seasonal cycle";
        let cycle = scope.strip_prefix("seasonal:").ok_or(inactive)?;
        if !configuration_active(cycle, now) {
            return Err(inactive.into());
        }
        let db = rusqlite::Connection::open_with_flags(
            source,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
        )?;
        db.busy_timeout(Duration::from_secs(5))?;
        let identity = Self::registered_identity(&db, cycle, now)?.ok_or(inactive)?;
        Ok(Some(Self {
            source,
            cycle,
            identity,
        }))
    }

    // Always acquire the destination write transaction first; never hold a
    // source writer lock during the calculation or the destination lock wait.
    // The short source timeout also avoids hanging on a reversed lock order
    // from another process. No changes are made to the source transaction.
    pub(super) fn lock(&self, destination: &Path) -> Result<SeasonalGuard<'_>, Failure> {
        if leaderboard::publication_same_file(self.source, destination)? {
            return Err("average refresh source and destination became aliased".into());
        }
        let db = rusqlite::Connection::open_with_flags(
            self.source,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE,
        )?;
        db.busy_timeout(Duration::from_millis(250))?;
        db.execute_batch("BEGIN IMMEDIATE")?;
        let guard = SeasonalGuard { db, fence: self };
        guard.verify()?;
        Ok(guard)
    }
}

fn configuration_active(cycle: &str, now: i64) -> bool {
    configured_window_active(&crate::config::Config::from_env(), cycle, now)
}
fn configured_window_active(conf: &crate::config::Config, cycle: &str, now: i64) -> bool {
    conf.active_leaderboard_cycle(now) == Some(cycle)
        // The leaderboard helper permits the exact configured end instant;
        // for publication the season end is exclusive.
        && conf.archive_end(cycle, now.saturating_add(1)).is_none()
}

pub(super) struct SeasonalGuard<'a> {
    db: rusqlite::Connection,
    fence: &'a SeasonalFence<'a>,
}
impl SeasonalGuard<'_> {
    pub(super) fn verify(&self) -> Result<(), Failure> {
        let now = crate::now_ms();
        if !configuration_active(self.fence.cycle, now)
            || SeasonalFence::registered_identity(&self.db, self.fence.cycle, now)?.as_ref()
                != Some(&self.fence.identity)
        {
            return Err("inactive Seasonal cycle or changed registered identity at average publication completion".into());
        }
        Ok(())
    }
}
pub(super) fn run_job(
    scope: String,
    source: &Path,
    dest: &Path,
    worker: &Path,
    timeout: u64,
) -> Result<Value, Failure> {
    if !source.is_file() || !dest.is_file() || leaderboard::publication_same_file(source, dest)? {
        return Err(
            "average refresh requires distinct existing source and publication databases".into(),
        );
    }
    let started_at = crate::now_ms();
    let fence = SeasonalFence::load(&scope, source, started_at)?;
    let expected_current = average_writer::current(dest, &scope)?;
    let result = (|| {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        let payloads = rt.block_on(calculate(worker, source, &scope, started_at, timeout))?;
        average_writer::publish_scoped(
            dest,
            Batch {
                scope: scope.clone(),
                expected_current,
                started_at,
                generated_at: crate::now_ms().max(started_at),
                payloads,
            },
            fence.as_ref(),
        )
    })();
    if result.is_err() {
        let _ = average_writer::mark_failure(
            dest,
            &scope,
            expected_current,
            started_at,
            fence.as_ref(),
        );
    }
    result
}
pub(crate) fn run() -> i32 {
    let mut args = std::env::args_os().skip(2);
    let scope = args.next().and_then(|v| v.into_string().ok());
    let source = args.next();
    let dest = args.next();
    let worker = args.next();
    let supplied = args.next();
    let check = supplied.as_deref() == Some(std::ffi::OsStr::new("--check-current"));
    let timeout = supplied
        .as_ref()
        .and_then(|v| v.to_str())
        .and_then(|s| s.parse::<u64>().ok())
        .filter(|t| (1..=DEFAULT_BUDGET_MS).contains(t));
    let (Some(scope), Some(source), Some(dest), Some(worker), None) =
        (scope, source, dest, worker, args.next())
    else {
        eprintln!(
            "refresh-average-publication SCOPE SOURCE_SQLITE PUBLICATION_SQLITE RUST_WORKER [TIMEOUT_MS | --check-current]"
        );
        return 2;
    };
    if supplied.is_some() && !check && timeout.is_none() {
        eprintln!("invalid average worker timeout");
        return 2;
    }
    let result = if check {
        average_writer::check_current(Path::new(&dest), &scope)
    } else {
        run_job(
            scope,
            Path::new(&source),
            Path::new(&dest),
            Path::new(&worker),
            timeout.unwrap_or(DEFAULT_BUDGET_MS),
        )
    };
    match result {
        Ok(value) => {
            println!("{value}");
            0
        }
        Err(e) => {
            eprintln!("native average publication failed: {e}");
            1
        }
    }
}

#[test]
fn season_publication_windows_have_exclusive_end_and_reject_ties() {
    let conf = crate::config::Config::from_map(&std::collections::HashMap::from([
        ("SEASONAL_ENABLED".into(), "true".into()),
        ("SEASONAL_CYCLE_ID".into(), "s2".into()),
        ("SEASONAL_STARTS_AT".into(), "1798232400000".into()),
        ("SEASONAL_ENDS_AT".into(), "1798232400002".into()),
        ("SEASONAL_UPSTREAM_CONTRACT".into(), "direct_profile".into()),
    ]));
    let now = 1798232400000;
    assert!(!configured_window_active(&conf, "s2", now - 1));
    assert!(configured_window_active(&conf, "s2", now));
    assert!(configured_window_active(&conf, "s2", now + 1));
    assert!(!configured_window_active(&conf, "s2", now + 2));
    let db = rusqlite::Connection::open_in_memory().unwrap();
    db.execute_batch(
        "CREATE TABLE season_cycles(mode,cycle_id,starts_at,ends_at,enabled,upstream_contract);
        INSERT INTO season_cycles VALUES('seasonal','s2',100,102,1,'direct_profile');",
    )
    .unwrap();
    let active = |cycle, at| {
        SeasonalFence::registered_identity(&db, cycle, at)
            .unwrap()
            .is_some()
    };
    assert!(!active("s2", 99));
    assert!(active("s2", 100));
    assert!(active("s2", 101));
    assert!(!active("s2", 102));
    db.execute_batch(
        "INSERT INTO season_cycles VALUES('seasonal','s3',100,NULL,1,'direct_profile');",
    )
    .unwrap();
    assert!(!active("s2", 101));
    assert!(!active("s3", 101));
}
