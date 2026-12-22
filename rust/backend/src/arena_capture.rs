use crate::{
    arena_normalized_writer::{self, LeaseGuard, Summary},
    arena_wire, now_ms,
    snapshot_capture::Input,
    snapshot_upstream, stored_profile_publication, tarkov_profile_parser, tracked_profile_sync,
};
use rusqlite::{Connection, OpenFlags, TransactionBehavior};
use serde_json::{Value, json};
use std::{env, error::Error, io::Read, path::PathBuf, time::Duration};
type AnyResult<T> = Result<T, Box<dyn Error>>;
const LIMIT: u64 = 8 * 1024 * 1024;
const MAX_SAFE: i64 = 9_007_199_254_740_991;

#[derive(Clone)]
pub(crate) struct Job {
    pub(crate) db: PathBuf,
    pub(crate) aid: i64,
    pub(crate) expected: i64,
    pub(crate) at: i64,
    pub(crate) lease: Option<String>,
}
impl Job {
    fn lease(&self) -> AnyResult<Option<LeaseGuard<'_>>> {
        let Some(owner) = self.lease.as_deref() else {
            return Ok(None);
        };
        let max_age = env::var("ARENA_PROFILE_SYNC_LEASE_MS")
            .ok()
            .filter(|v| !v.is_empty())
            .map(|v| v.parse::<i64>())
            .transpose()?
            .unwrap_or(30 * 60_000);
        if !(1..=86_400_000).contains(&max_age) {
            return Err("invalid Arena lease lifetime".into());
        }
        Ok(Some(LeaseGuard { owner, max_age }))
    }
}
fn positive(v: &str) -> AnyResult<i64> {
    let n = v.parse::<i64>()?;
    if !(1..=MAX_SAFE).contains(&n) {
        return Err("invalid Arena ID or timestamp".into());
    }
    Ok(n)
}
fn job() -> AnyResult<Job> {
    let mut args = env::args_os().skip(2);
    let db = args.next().ok_or("missing Arena players database")?.into();
    let next = |v: Option<std::ffi::OsString>| {
        v.and_then(|v| v.into_string().ok())
            .ok_or("missing Arena ID or timestamp")
    };
    let aid = positive(&next(args.next())?)?;
    let expected =
        tarkov_profile_parser::profile_updated_at(&json!(positive(&next(args.next())?)?))
            .ok_or("invalid expected Arena timestamp")?;
    let (mut at, mut lease) = (None, None);
    while let Some(flag) = args.next() {
        let value = next(args.next())?;
        match flag.to_str() {
            Some("--captured-at") if at.is_none() => at = Some(positive(&value)?),
            Some("--lease-owner") if lease.is_none() && !value.is_empty() && value.len() <= 128 => {
                lease = Some(value)
            }
            _ => return Err("unknown, duplicate or invalid Arena capture option".into()),
        }
    }
    Ok(Job {
        db,
        aid,
        expected,
        at: at.unwrap_or_else(now_ms),
        lease,
    })
}
pub(crate) fn store(job: &Job, bytes: &[u8]) -> AnyResult<Value> {
    store_with_receipt(job, bytes).map(|(result, _)| result)
}

fn valid_counters(value: &Value) -> bool {
    value.is_object() || value.as_array().is_some_and(Vec::is_empty)
}

#[test]
fn empty_arena_counters_match_an_empty_map() {
    let profile = |groups: Value| json!({"stat":{"arenaOverAllCounters":groups}});
    assert!(valid_counters(&json!([])));
    assert!(valid_counters(&json!({})));
    assert_eq!(
        arena_wire::parse(&profile(json!([]))).unwrap(),
        arena_wire::parse(&profile(json!({}))).unwrap()
    );
    for invalid in [Value::Null, json!([{}]), json!(false), json!("")] {
        assert!(!valid_counters(&invalid));
    }
}

/// Preserve the public capture result even when the follow-up dirty marker
/// fails. The separate bit witnesses the writes for shutdown, not API success.
pub(crate) fn store_with_receipt(job: &Job, bytes: &[u8]) -> AnyResult<(Value, bool)> {
    let mut raw: Value =
        serde_json::from_slice(bytes).map_err(|_| "invalid raw Arena profile JSON")?;
    if tarkov_profile_parser::number(&raw["aid"]) != Some(job.aid as f64)
        || !raw["info"].is_object()
    {
        return Err("Arena source profile identity is invalid".into());
    }
    if !valid_counters(&raw["stat"]["arenaOverAllCounters"]) {
        return Err("Arena source profile counters are missing".into());
    }
    let observed = tarkov_profile_parser::profile_updated_at(&raw["updated"]);
    let Some(observed) = observed.filter(|n| *n >= job.expected - 1000) else {
        return Ok((json!({"state":"stale","actualUpdatedAt":observed}), true));
    };
    let version = observed.max(job.expected);
    raw["updated"] = json!(version);
    let parsed = arena_wire::parse(&raw)?;
    let input = Input {
        aid: job.aid,
        upstream_updated_at: version,
        captured_at: job.at,
        achievement_ids: snapshot_upstream::achievement_ids(bytes)?,
        stats: parsed["stats"]
            .as_object()
            .ok_or("Arena stats projection missing")?
            .clone(),
    };
    let mut db = Connection::open_with_flags(
        &job.db,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    db.busy_timeout(Duration::from_millis(250))?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if let Some(lease) = job.lease()? {
        arena_normalized_writer::lease_guard(&tx, &lease)?;
    }
    let excluded: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM excluded_players WHERE aid=?1)",
        [job.aid],
        |r| r.get(0),
    )?;
    if excluded {
        return Ok((
            json!({"state":"excluded","profileUpdatedAt":version}),
            tx.rollback().is_ok(),
        ));
    }
    let state = stored_profile_publication::publish_arena_locked(&tx, &input, job.at)?;
    if state == "population_limit" {
        return Ok((
            json!({"state":state,"profileUpdatedAt":version}),
            tx.rollback().is_ok(),
        ));
    }
    let mut rows = Summary {
        aid: job.aid,
        upstream_version: version,
        ..Summary::default()
    };
    arena_normalized_writer::write_rows(&tx, &parsed, job.at, &mut rows)?;
    tx.commit()?;
    let complete = (rows.current_rows == 0 && rows.history_rows == 0)
        || tracked_profile_sync::mark_average_dirty("arena", job.at);
    Ok((
        json!({"state":state,"profileUpdatedAt":version,"schemaVersion":parsed["stats"]["arenaProfile"]["parserVersion"],
        "currentRows":rows.current_rows,"historyRows":rows.history_rows}),
        complete,
    ))
}
fn execute() -> AnyResult<Value> {
    let job = job()?;
    let mut bytes = Vec::new();
    std::io::stdin()
        .lock()
        .take(LIMIT + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > LIMIT {
        return Err("raw Arena input too large".into());
    }
    store(&job, &bytes)
}
pub(crate) fn check_lease(job: &Job) -> AnyResult<()> {
    if let Some(lease) = job.lease()? {
        let db = Connection::open_with_flags(
            &job.db,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        db.busy_timeout(Duration::from_millis(250))?;
        arena_normalized_writer::lease_guard(&db, &lease)?;
    }
    Ok(())
}
pub(crate) async fn with_network(
    job: &Job,
    source: &crate::tracked_pve_http::Source,
) -> AnyResult<Value> {
    check_lease(job)?;
    let raw = tracked_profile_sync::fetch(&source.client, &source.arena_url(job.aid)).await?;
    match raw {
        tracked_profile_sync::Profile::Missing => Ok(json!({"state":"not_found"})),
        tracked_profile_sync::Profile::Found(profile) => store(job, profile.get().as_bytes()),
    }
}
fn execute_live() -> AnyResult<Value> {
    let job = job()?;
    let source =
        crate::tracked_pve_http::Source::connect().ok_or("Arena public source unavailable")?;
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(with_network(&job, &source))
}
pub(crate) fn run_live() -> i32 {
    run_result(execute_live())
}
pub(crate) fn run() -> i32 {
    run_result(execute())
}
fn run_result(result: AnyResult<Value>) -> i32 {
    match result {
        Ok(result) => {
            crate::log_json(&result);
            0
        }
        Err(error) => {
            eprintln!("Arena profile publication failed: {error}");
            if error
                .downcast_ref::<rusqlite::Error>()
                .and_then(rusqlite::Error::sqlite_error_code)
                .is_some_and(|code| {
                    matches!(
                        code,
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
