//! Native achievement baseline publication. Regular also commits its risk-owner index.
use crate::average_refresh;
use rusqlite::{Connection, OpenFlags, OptionalExtension, TransactionBehavior, params};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{collections::BTreeSet, path::Path, time::Duration};

const MAX_JSON: u64 = 1024 * 1024;
const MAX_SAFE: i64 = 9_007_199_254_740_991;
const SCHEMA: &str = "CREATE TABLE IF NOT EXISTS achievement_baseline_publications (
    mode TEXT PRIMARY KEY CHECK(mode IN ('regular','pve')),
    generation INTEGER NOT NULL, generated_at INTEGER NOT NULL,
    total INTEGER NOT NULL, achievements_json TEXT NOT NULL)";
type Failure = Box<dyn std::error::Error>;

const REGULAR_ATTEMPTS: u8 = 3;
const SOURCE_RETRY_PAUSE: Duration = Duration::from_millis(750);

// A typed rejection from the existing data_version fence, not a string
// supplied by a worker or a database error.
#[derive(Debug)]
struct SourceChanged;
impl std::fmt::Display for SourceChanged {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        out.write_str("Regular achievement source changed during calculation")
    }
}
impl std::error::Error for SourceChanged {}

// Night exposes only these bounded codes, never SQLite/worker error text.
// Preserve the original error for the separately invoked operator CLI.
pub(super) fn failure_reason(error: &(dyn std::error::Error + 'static)) -> &'static str {
    if let Some(error) = error.downcast_ref::<rusqlite::Error>() {
        return match error.sqlite_error_code() {
            Some(rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked) => {
                "database_busy"
            }
            Some(rusqlite::ErrorCode::DiskFull) => "database_full",
            Some(rusqlite::ErrorCode::CannotOpen) => "database_open",
            Some(rusqlite::ErrorCode::ReadOnly | rusqlite::ErrorCode::PermissionDenied) => {
                "permission_denied"
            }
            _ => "database_error",
        };
    }
    if let Some(error) = error.downcast_ref::<std::io::Error>() {
        return match error.kind() {
            std::io::ErrorKind::NotFound => "missing_input",
            std::io::ErrorKind::PermissionDenied => "permission_denied",
            _ => "io_error",
        };
    }
    // Exact local messages emitted by the publication and worker boundary.
    // Unknown messages deliberately fall back to a fixed code.
    match error.to_string().as_str() {
        "Regular achievement source changed during calculation" => "source_changed",
        "achievement baseline changed during calculation" => "pointer_changed",
        "Regular achievement and risk references observed different populations" => {
            "population_changed"
        }
        "achievement baseline generation limit reached" => "generation_limit",
        "achievement publication requires an existing SQLite file"
        | "native calculation requires existing worker and source files" => "missing_input",
        "native worker timed out" => "worker_timeout",
        "native worker exited unsuccessfully"
        | "native worker did not produce the requested scope" => "worker_failed",
        "native worker reply was truncated"
        | "invalid native worker reply"
        | "native worker reply did not contain a result"
        | "native worker response exceeded its output limit" => "worker_invalid_reply",
        _ => "unknown",
    }
}

#[test]
fn failure_codes_do_not_forward_sqlite_or_unknown_messages() {
    for (code, expected) in [
        (rusqlite::ffi::SQLITE_BUSY, "database_busy"),
        (rusqlite::ffi::SQLITE_LOCKED, "database_busy"),
        (rusqlite::ffi::SQLITE_FULL, "database_full"),
        (rusqlite::ffi::SQLITE_CANTOPEN, "database_open"),
        (rusqlite::ffi::SQLITE_READONLY, "permission_denied"),
        (rusqlite::ffi::SQLITE_CONSTRAINT, "database_error"),
    ] {
        let failure = rusqlite::Error::SqliteFailure(
            rusqlite::ffi::Error::new(code),
            Some("private payload".into()),
        );
        assert_eq!(failure_reason(&failure), expected);
    }
    let unknown: Failure = "private payload".into();
    assert_eq!(failure_reason(unknown.as_ref()), "unknown");
    let conflict: Failure = SourceChanged.into();
    assert_eq!(failure_reason(conflict.as_ref()), "source_changed");
    assert!(conflict.is::<SourceChanged>());
    let text: Failure = "Regular achievement source changed during calculation".into();
    assert!(!text.is::<SourceChanged>());
}

pub(super) struct PublishFailure {
    pub(super) step: &'static str,
    pub(super) reason: &'static str,
    pub(super) attempts: u8,
    detail: Failure,
}
impl std::fmt::Display for PublishFailure {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Display::fmt(&self.detail, out)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Mode {
    Pve,
    Regular,
}
impl Mode {
    pub(super) fn name(self) -> &'static str {
        match self {
            Self::Pve => "pve",
            Self::Regular => "regular",
        }
    }
}
#[derive(Deserialize)]
struct Estimate {
    mode: String,
    total: i64,
    achievements: Vec<Achievement>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Achievement {
    #[serde(rename = "ach_id")]
    id: String,
    owners: i64,
    hours_owners: Option<i64>,
    mean_hours: f64,
    std_hours: f64,
    early_hours: f64,
    unlock_hours: f64,
}
pub(super) fn check(value: Value, mode: Mode) -> Result<(i64, String, usize), Failure> {
    let parsed: Estimate =
        serde_json::from_value(value.clone()).map_err(|_| "invalid native achievement estimate")?;
    if parsed.mode != mode.name() || !(0..=MAX_SAFE).contains(&parsed.total) {
        return Err(
            "native achievement estimate describes another mode or invalid population".into(),
        );
    }
    let mut unique = BTreeSet::new();
    for row in &parsed.achievements {
        if row.id.is_empty()
            || row.id.len() > 512
            || !unique.insert(&row.id)
            || !(1..=parsed.total).contains(&row.owners)
            || row
                .hours_owners
                .is_some_and(|count| !(0..=row.owners).contains(&count))
            || [
                row.mean_hours,
                row.std_hours,
                row.early_hours,
                row.unlock_hours,
            ]
            .iter()
            .any(|n| !n.is_finite() || *n < 0.0)
        {
            return Err(
                "native achievement estimate includes an invalid or duplicate achievement".into(),
            );
        }
    }
    let text = serde_json::to_string(&value["achievements"])?;
    if text.len() as u64 > MAX_JSON {
        return Err("achievement publication exceeds native reader limit".into());
    }
    Ok((parsed.total, text, parsed.achievements.len()))
}
// The worker explicitly declines legacy object/numeric payloads. Keep that
// well-defined SQLite JSON1 behavior in Rust instead of reviving Node.
fn legacy_value(db: &Connection, mode: Mode) -> Result<Value, Failure> {
    use rusqlite::types::ValueRef;
    let (source, filter) = if mode == Mode::Regular {
        ("players", "1=1")
    } else {
        ("mode_players", "p.mode='pve'")
    };
    let eligible =
        format!("{filter} AND NOT EXISTS(SELECT 1 FROM excluded_players e WHERE e.aid=p.aid)");
    let total = db.query_row(
        &format!("SELECT COUNT(*) FROM {source} p WHERE {eligible}"),
        [],
        |r| r.get::<_, i64>(0),
    )?;
    let sql=format!("WITH expanded AS (SELECT DISTINCT p.aid,j.value AS ach_id,p.hours FROM {source} p,json_each(p.achievements) j
          WHERE {eligible} AND p.achievements IS NOT NULL AND p.achievements!=''),
        ranked AS (SELECT ach_id,hours,COUNT(*) OVER(PARTITION BY ach_id) owners,
          AVG(hours) OVER(PARTITION BY ach_id) mean_hours,AVG(hours*hours) OVER(PARTITION BY ach_id) mean_sq,
          ROW_NUMBER() OVER(PARTITION BY ach_id ORDER BY hours) rn FROM expanded)
        SELECT ach_id,MAX(owners),MAX(mean_hours),MAX(mean_sq),
          MIN(CASE WHEN rn=CAST((owners+4)/5 AS INTEGER) THEN hours END),
          MIN(CASE WHEN rn=CASE WHEN owners>=500 THEN CAST((owners+99)/100 AS INTEGER)
               ELSE CAST((owners+19)/20 AS INTEGER) END THEN hours END)
        FROM ranked GROUP BY ach_id ORDER BY ach_id");
    let mut statement = db.prepare(&sql)?;
    let mut rows = statement.query([])?;
    let mut achievements = Vec::new();
    while let Some(row) = rows.next()? {
        if achievements.len() >= 4096 {
            return Err("legacy achievement estimate exceeds its row limit".into());
        }
        let id = match row.get_ref(0)? {
            ValueRef::Null => "null".into(),
            ValueRef::Integer(n) => n.to_string(),
            ValueRef::Real(n) if n.is_finite() => ryu_js::Buffer::new().format_finite(n).into(),
            ValueRef::Text(s) => std::str::from_utf8(s)?.to_owned(),
            _ => return Err("unsupported legacy achievement ID".into()),
        };
        let mean = row.get::<_, Option<f64>>(2)?.unwrap_or(0.0);
        let square = row.get::<_, Option<f64>>(3)?.unwrap_or(0.0);
        let hours = |at| {
            row.get::<_, Option<f64>>(at)
                .map(|v| v.filter(|n| n.is_finite()).unwrap_or(mean))
        };
        achievements.push(json!({"ach_id":id,"owners":row.get::<_,i64>(1)?,"meanHours":mean,
            "stdHours":(square-mean*mean).max(0.0).sqrt(),"earlyHours":hours(4)?,"unlockHours":hours(5)?}));
    }
    Ok(json!({"mode":mode.name(),"total":total,"achievements":achievements}))
}
fn token(db: &Connection, mode: Mode) -> rusqlite::Result<Option<(i64, i64)>> {
    db.query_row(
        "SELECT generation,generated_at FROM achievement_baseline_publications WHERE mode=?1",
        [mode.name()],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )
    .optional()
}
fn existing_token(db: &Connection, mode: Mode) -> rusqlite::Result<Option<(i64, i64)>> {
    let table=db.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='achievement_baseline_publications' AND type='table')",
        [],|r|r.get::<_,bool>(0))?;
    if table { token(db, mode) } else { Ok(None) }
}
#[derive(Clone, Copy, PartialEq, Eq)]
struct ServingTokens {
    baseline: Option<(i64, i64)>,
    owners: Option<(i64, i64)>,
    regular_schema: Option<i64>,
}
fn serving_tokens(db: &Connection, mode: Mode) -> rusqlite::Result<ServingTokens> {
    let baseline = existing_token(db, mode)?;
    let owners = if mode == Mode::Regular && db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='regular_risk_reference_state' AND type='table')",
        [], |r| r.get::<_, bool>(0),
    )? {
        db.query_row("SELECT generated_at,total FROM regular_risk_reference_state WHERE id=1",
            [], |r| Ok((r.get(0)?, r.get(1)?))).optional()?
    } else {
        None
    };
    // The standalone owners publisher uses wall-clock time, not a monotone
    // generation. Its mandatory DROP/CREATE of owner invalidation triggers
    // changes the SQLite schema cookie even if (generated_at,total) repeats.
    // Treat any concurrent DDL conservatively as a non-retryable conflict.
    let regular_schema = if mode == Mode::Regular {
        Some(db.pragma_query_value(None, "schema_version", |r| r.get(0))?)
    } else {
        None
    };
    Ok(ServingTokens {
        baseline,
        owners,
        regular_schema,
    })
}
fn pin_tokens(expected: &mut Option<ServingTokens>, current: ServingTokens) -> Result<(), Failure> {
    if expected.is_some_and(|prior| prior != current) {
        return Err("achievement baseline changed during calculation".into());
    }
    *expected = Some(current); // unchanged after the first successful pin
    Ok(())
}
fn failure_at(step: &'static str, detail: Failure) -> PublishFailure {
    PublishFailure {
        step,
        reason: if step == "validate" {
            "invalid_estimate"
        } else {
            failure_reason(detail.as_ref())
        },
        attempts: 1,
        detail,
    }
}
pub(super) fn publish(path: &Path, worker: &Path, mode: Mode) -> Result<Value, PublishFailure> {
    publish_attempt(path, worker, mode, &mut None)
}
fn publish_attempt(
    path: &Path,
    worker: &Path,
    mode: Mode,
    expected: &mut Option<ServingTokens>,
) -> Result<Value, PublishFailure> {
    let mut step = "prepare";
    publish_inner(path, worker, mode, &mut step, expected)
        .map_err(|detail| failure_at(step, detail))
}
pub(super) fn publish_regular_with_retry(
    path: &Path,
    worker: &Path,
) -> Result<Value, PublishFailure> {
    retry_regular(
        |expected| publish_attempt(path, worker, Mode::Regular, expected),
        || std::thread::sleep(SOURCE_RETRY_PAUSE),
    )
}
fn retry_regular(
    mut publish: impl FnMut(&mut Option<ServingTokens>) -> Result<Value, PublishFailure>,
    mut pause: impl FnMut(),
) -> Result<Value, PublishFailure> {
    let mut expected = None;
    let mut attempt = 1;
    loop {
        // Each call opens a new connection, captures its own source version,
        // runs a new worker, validates the result and obtains its own write
        // transaction. The failed transaction is dropped before retrying.
        match publish(&mut expected) {
            Ok(mut receipt) => {
                receipt["attempts"] = json!(attempt);
                return Ok(receipt);
            }
            Err(mut failure) => {
                failure.attempts = attempt;
                if attempt == REGULAR_ATTEMPTS || !failure.detail.is::<SourceChanged>() {
                    return Err(failure);
                }
                pause();
                attempt += 1;
            }
        }
    }
}
#[test]
fn retry_keeps_original_pair_when_a_competitor_publishes_during_backoff() {
    // Exercise the real retry controller and SQLite token checks; inject the
    // competing commit exactly at the pause boundary rather than a flaky
    // timed race. Native worker races are also covered by CLI tests.
    let db = Connection::open_in_memory().unwrap();
    db.execute_batch(SCHEMA).unwrap();
    db.execute_batch("INSERT INTO achievement_baseline_publications VALUES('regular',1,1,1,'[]');
        CREATE TABLE regular_risk_reference_state(id INTEGER PRIMARY KEY,generated_at INTEGER,total INTEGER);
        INSERT INTO regular_risk_reference_state VALUES(1,1,1);").unwrap();
    let calculations = std::cell::Cell::new(0);
    let result = retry_regular(
        |expected| {
            let prior = serving_tokens(&db, Mode::Regular).unwrap();
            pin_tokens(expected, prior).map_err(|e| failure_at("prepare", e))?;
            calculations.set(calculations.get() + 1);
            Err(failure_at("commit", SourceChanged.into()))
        },
        || {
            db.execute_batch("BEGIN IMMEDIATE;
                UPDATE achievement_baseline_publications SET generation=2,generated_at=2 WHERE mode='regular';
                UPDATE regular_risk_reference_state SET generated_at=2 WHERE id=1;
                COMMIT;").unwrap();
        },
    ).unwrap_err();
    assert_eq!(result.reason, "pointer_changed");
    assert_eq!(result.attempts, 2);
    assert_eq!(calculations.get(), 1);
    let winner = serving_tokens(&db, Mode::Regular).unwrap();
    assert_eq!(winner.baseline, Some((2, 2)));
    assert_eq!(winner.owners, Some((2, 1)));
}
#[test]
fn retry_refuses_owner_rebuild_with_identical_timestamp_and_population() {
    // Use the real native owner's stage, passing an identical wall-clock
    // timestamp to simulate a same-millisecond rebuild/clock rollback.
    let mut db = Connection::open_in_memory().unwrap();
    db.execute_batch(SCHEMA).unwrap();
    db.execute_batch(
        "CREATE TABLE players(aid INTEGER PRIMARY KEY,hours REAL,achievements TEXT);
        CREATE TABLE excluded_players(aid INTEGER PRIMARY KEY);
        INSERT INTO players VALUES(1,10,'[\"old\"]');
        INSERT INTO achievement_baseline_publications VALUES('regular',1,1,1,'[]');",
    )
    .unwrap();
    {
        let tx = db.transaction().unwrap();
        crate::regular_risk_owner_publish::stage(&tx, 42).unwrap();
        tx.commit().unwrap();
    }
    let prior = serving_tokens(&db, Mode::Regular).unwrap();
    let tx = db.transaction().unwrap();
    tx.execute(
        "UPDATE players SET achievements='[\"winner\"]' WHERE aid=1",
        [],
    )
    .unwrap();
    crate::regular_risk_owner_publish::stage(&tx, 42).unwrap();
    tx.commit().unwrap();
    let winner = serving_tokens(&db, Mode::Regular).unwrap();
    assert_eq!(prior.baseline, winner.baseline);
    assert_eq!(prior.owners, winner.owners);
    assert_ne!(prior.regular_schema, winner.regular_schema);
    let mut pinned = Some(prior);
    let rejection = pin_tokens(&mut pinned, winner).unwrap_err();
    assert_eq!(failure_reason(rejection.as_ref()), "pointer_changed");
    assert_eq!(
        db.query_row(
            "SELECT ach_id FROM regular_risk_achievement_owners",
            [],
            |row| row.get::<_, String>(0)
        )
        .unwrap(),
        "winner"
    );
}
fn publish_inner(
    path: &Path,
    worker: &Path,
    mode: Mode,
    step: &mut &'static str,
    expected: &mut Option<ServingTokens>,
) -> Result<Value, Failure> {
    if !path.is_file() {
        return Err("achievement publication requires an existing SQLite file".into());
    }
    let mut db = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    db.busy_timeout(Duration::from_secs(5))?;
    let prior = if mode == Mode::Regular {
        // Read both serving pointers from one snapshot and pin them for the
        // entire logical publication, including every retry/backoff window.
        let read = db.transaction()?;
        let pair = serving_tokens(&read, mode)?;
        read.commit()?;
        pair
    } else {
        serving_tokens(&db, mode)?
    };
    pin_tokens(expected, prior)?;
    let source_version = if mode == Mode::Regular {
        Some(db.pragma_query_value(None, "data_version", |r| r.get::<_, i64>(0))?)
    } else {
        None
    };
    *step = "worker";
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let value = rt.block_on(average_refresh::worker_request(
        worker,
        path,
        "SQLITE_PATH",
        json!({"kind":"achievement_publication","mode":mode.name(),"args":[]}),
        120_000,
        MAX_JSON,
    ))?;
    let legacy = value.is_null();
    let value = if legacy {
        *step = "legacy_estimate";
        let read = db.transaction()?;
        let estimate = legacy_value(&read, mode)?;
        read.commit()?;
        estimate
    } else {
        value
    };
    *step = "validate";
    let (total, achievements, count) = check(value, mode)?;
    *step = "commit";
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    // A competing publication (including the owners-only writer) also
    // changes data_version. Never classify it as a retryable source change.
    if mode == Mode::Regular && serving_tokens(&tx, mode)? != prior {
        return Err("achievement baseline changed during calculation".into());
    }
    if let Some(version) = source_version
        && tx.pragma_query_value(None, "data_version", |r| r.get::<_, i64>(0))? != version
    {
        return Err(SourceChanged.into());
    }
    tx.execute_batch(SCHEMA)?;
    if token(&tx, mode)? != prior.baseline {
        return Err("achievement baseline changed during calculation".into());
    }
    let (prior_generation, prior_time) = prior.baseline.unwrap_or_default();
    let at = crate::now_ms().max(prior_time);
    let generation = at.max(prior_generation.saturating_add(1));
    if !(1..=MAX_SAFE).contains(&generation) {
        return Err("achievement baseline generation limit reached".into());
    }
    if mode == Mode::Regular {
        *step = "owners";
        let owners = crate::regular_risk_owner_publish::stage(&tx, at)?;
        if owners["total"].as_i64() != Some(total) {
            return Err(
                "Regular achievement and risk references observed different populations".into(),
            );
        }
    }
    *step = "commit";
    tx.execute("INSERT INTO achievement_baseline_publications(mode,generation,generated_at,total,achievements_json)
        VALUES(?1,?2,?3,?4,?5) ON CONFLICT(mode) DO UPDATE SET generation=excluded.generation,
        generated_at=excluded.generated_at,total=excluded.total,achievements_json=excluded.achievements_json",
        params![mode.name(),generation,at,total,achievements])?;
    tx.commit()?;
    Ok(
        json!({"mode":mode.name(),"generation":generation,"generatedAt":at,"total":total,"achievements":count,"calculation":if legacy{"native-sqlite-legacy"}else{"native-worker"}}),
    )
}
pub(crate) fn run(regular: bool) -> i32 {
    let mode = if regular { Mode::Regular } else { Mode::Pve };
    let mut args = std::env::args_os().skip(2);
    let parsed = match (args.next(), args.next(), args.next(), args.next()) {
        (Some(path), Some(worker), None, None) => Some((path, worker, false)),
        (Some(path), Some(worker), Some(flag), None)
            if regular && flag == "--retry-source-changed" =>
        {
            Some((path, worker, true))
        }
        _ => None,
    };
    let Some((path, worker, retry)) = parsed else {
        eprintln!(
            "publish-{}-achievement-baseline EXISTING_PLAYERS_SQLITE RUST_WORKER{}",
            mode.name(),
            if regular {
                " [--retry-source-changed]"
            } else {
                ""
            }
        );
        return 2;
    };
    let path = Path::new(&path);
    let worker = Path::new(&worker);
    let result = if retry {
        publish_regular_with_retry(path, worker)
    } else {
        publish(path, worker, mode)
    };
    match result {
        Ok(v) => {
            println!("{v}");
            0
        }
        Err(e) => {
            if retry {
                println!(
                    "{}",
                    json!({"mode":mode.name(),"status":"failed","step":e.step,"reason":e.reason,"attempts":e.attempts})
                );
            } else {
                eprintln!("{} achievement baseline not published: {e}", mode.name());
            }
            1
        }
    }
}
