//! Commit one complete native average publication without exposing a partial generation.
use rusqlite::{Connection, OpenFlags, OptionalExtension, TransactionBehavior, params};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{collections::BTreeMap, io::Read, path::Path, time::Duration};

const MAX_JSON: usize = 1024 * 1024;
pub(super) const MAX_INPUT: u64 = 12 * MAX_JSON as u64;
const MAX_SAFE: i64 = 9_007_199_254_740_991;
const MODES: [&str; 5] = [
    "teamFight",
    "lastHero",
    "checkpoint",
    "blastGang",
    "shootOutDuo",
];
const STATS: [&str; 2] = ["trimmed_mean", "median"];
const PERIODS: [&str; 2] = ["all", "90d"];
const SCHEMA:&str="
CREATE TABLE IF NOT EXISTS average_publication_current(scope TEXT PRIMARY KEY,generation INTEGER NOT NULL,generated_at INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS average_publication_payloads(scope TEXT NOT NULL,generation INTEGER NOT NULL,variant TEXT NOT NULL,
    generated_at INTEGER NOT NULL,payload_json TEXT NOT NULL,PRIMARY KEY(scope,generation,variant));
CREATE INDEX IF NOT EXISTS idx_average_publication_payload_lookup ON average_publication_payloads(scope,variant,generation);
CREATE TABLE IF NOT EXISTS average_publication_state(scope TEXT PRIMARY KEY,dirty_at INTEGER,last_started_at INTEGER,
    last_completed_at INTEGER,last_duration_ms INTEGER,last_error TEXT);
CREATE TABLE IF NOT EXISTS statistics_response_cache(cache_key TEXT PRIMARY KEY,payload_json TEXT NOT NULL,
    generated_at INTEGER NOT NULL,payload_bytes INTEGER NOT NULL);";
type Failure = Box<dyn std::error::Error>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Token {
    generation: i64,
    generated_at: i64,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Batch {
    pub(super) scope: String,
    #[serde(deserialize_with = "nullable_token")]
    pub(super) expected_current: Option<Token>,
    pub(super) started_at: i64,
    pub(super) generated_at: i64,
    pub(super) payloads: BTreeMap<String, Value>,
}
fn nullable_token<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<Token>, D::Error> {
    Option::<Token>::deserialize(d)
}
fn positive(v: i64) -> bool {
    (1..=MAX_SAFE).contains(&v)
}
fn nullable_identity(v: &Value, key: &str) -> bool {
    v.get(key).is_some_and(Value::is_null)
}
fn validate(batch: &Batch) -> Result<Vec<(&str, String)>, Failure> {
    let scope = batch.scope.as_str();
    let seasonal = scope
        .strip_prefix("seasonal:")
        .filter(|id| crate::config::cycle(id).as_deref() == Some(*id));
    if !matches!(scope, "regular" | "pve" | "arena") && seasonal.is_none() {
        return Err("unsupported average publication scope".into());
    }
    if !positive(batch.started_at)
        || !positive(batch.generated_at)
        || batch.generated_at < batch.started_at
        || batch
            .expected_current
            .is_some_and(|t| !positive(t.generation) || !positive(t.generated_at))
    {
        return Err("invalid average publication timestamp or token".into());
    }
    let count = if scope == "arena" {
        MODES.len() * STATS.len()
    } else {
        STATS.len() * PERIODS.len()
    };
    if batch.payloads.len() != count {
        return Err("incomplete average publication batch".into());
    }
    let mut result = Vec::with_capacity(count);
    let mut add = |key: String, ok: &dyn Fn(&Value) -> bool| -> Result<(), Failure> {
        let (key, value) = batch
            .payloads
            .get_key_value(&key)
            .ok_or("missing required average publication variant")?;
        if !ok(value) {
            return Err("average publication variant identity does not match".into());
        }
        let data = serde_json::to_string(value)?;
        if data.len() > MAX_JSON {
            return Err("average publication payload exceeds the native reader limit".into());
        }
        result.push((key.as_str(), data));
        Ok(())
    };
    if scope == "arena" {
        for mode in MODES {
            for statistic in STATS {
                add(format!("standard:{mode}:{statistic}"), &|body| {
                    let f = &body["filterIdentity"];
                    f["mode"] == mode
                        && f["statistic"] == statistic
                        && f["dimension"] == "matches"
                        && f["metric"] == "players"
                        && ["minMatches", "maxMatches", "minHours", "maxHours"]
                            .iter()
                            .all(|key| nullable_identity(f, key))
                })?;
            }
        }
    } else {
        let mode = if seasonal.is_some() {
            "seasonal"
        } else {
            scope
        };
        let cycle = seasonal.unwrap_or("persistent");
        for statistic in STATS {
            for period in PERIODS {
                add(format!("standard:{statistic}:{period}"), &|body| {
                    if let Some(cycle) = seasonal {
                        return crate::seasonal_population::valid_standard_body(
                            body, cycle, statistic, period,
                        );
                    }
                    body["mode"] == mode
                        && body["cycleId"] == cycle
                        && body["dimension"] == "hours"
                        && body["metric"] == "players"
                        && body["statistic"] == statistic
                        && body["period"] == period
                })?;
            }
        }
    }
    Ok(result)
}
fn token(db: &Connection, scope: &str) -> rusqlite::Result<Option<Token>> {
    db.query_row(
        "SELECT generation,generated_at FROM average_publication_current WHERE scope=?1",
        [scope],
        |row| {
            Ok(Token {
                generation: row.get(0)?,
                generated_at: row.get(1)?,
            })
        },
    )
    .optional()
}
pub(super) fn current(path: &Path, scope: &str) -> Result<Option<Token>, Failure> {
    if !path.is_file() {
        return Err("average publication requires an existing explicit SQLite database".into());
    }
    let db = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    db.busy_timeout(Duration::from_secs(5))?;
    let exists=db.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='average_publication_current')",
        [],|row|row.get::<_,bool>(0))?;
    Ok(if exists { token(&db, scope)? } else { None })
}
/// Read one SQLite snapshot, using the exact HTTP validator for every Seasonal
/// standard variant. Never repair/migrate or start a worker on this path.
pub(super) fn check_current(path: &Path, scope: &str) -> Result<Value, Failure> {
    use rusqlite::types::ValueRef;
    let cycle = scope
        .strip_prefix("seasonal:")
        .filter(|id| crate::config::canonical_cycle(id).is_some())
        .ok_or("current average check requires a Seasonal scope")?;
    let invalid = || json!({"valid":false});
    match std::fs::metadata(path) {
        Ok(meta) if meta.is_file() => {}
        Ok(_) => return Err("average current check requires a SQLite file".into()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(invalid()),
        Err(err) => return Err(err.into()),
    }
    let mut db = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    db.busy_timeout(Duration::from_secs(5))?;
    let tx = db.transaction()?;
    for table in [
        "average_publication_current",
        "average_publication_payloads",
        "average_publication_state",
    ] {
        if !tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name=?1 AND type='table')",
            [table],
            |r| r.get::<_, bool>(0),
        )? {
            return Ok(invalid());
        }
    }
    let current = tx
        .query_row(
            "SELECT generation,generated_at FROM average_publication_current WHERE scope=?1",
            [scope],
            |r| {
                Ok(match (r.get_ref(0)?, r.get_ref(1)?) {
                    (ValueRef::Integer(generation), ValueRef::Integer(generated_at))
                        if positive(generation) && positive(generated_at) =>
                    {
                        Some(Token {
                            generation,
                            generated_at,
                        })
                    }
                    _ => None,
                })
            },
        )
        .optional()?
        .flatten();
    let Some(token) = current else {
        return Ok(invalid());
    };
    let mut expected = STATS
        .iter()
        .flat_map(|stat| {
            PERIODS
                .iter()
                .map(move |period| (format!("standard:{stat}:{period}"), (*stat, *period)))
        })
        .collect::<BTreeMap<_, _>>();
    let mut statement = tx.prepare(
        "SELECT p.variant,p.generated_at,
          CASE WHEN length(CAST(p.payload_json AS BLOB))<=?3 THEN p.payload_json END,
          s.last_error
         FROM average_publication_payloads p LEFT JOIN average_publication_state s ON s.scope=p.scope
         WHERE p.scope=?1 AND p.generation=?2 LIMIT 5")?;
    let mut rows = statement.query(params![scope, token.generation, MAX_JSON as i64])?;
    while let Some(row) = rows.next()? {
        let (ValueRef::Text(variant), ValueRef::Integer(at), ValueRef::Text(raw)) =
            (row.get_ref(0)?, row.get_ref(1)?, row.get_ref(2)?)
        else {
            return Ok(invalid());
        };
        if at != token.generated_at
            || matches!(row.get_ref(3)?,ValueRef::Integer(n) if !(-MAX_SAFE..=MAX_SAFE).contains(&n))
        {
            return Ok(invalid());
        }
        let Ok(variant) = std::str::from_utf8(variant) else {
            return Ok(invalid());
        };
        let Some((stat, period)) = expected.remove(variant) else {
            return Ok(invalid());
        };
        let Ok(body) = serde_json::from_slice::<Value>(raw) else {
            return Ok(invalid());
        };
        if !crate::seasonal_population::valid_standard_body(&body, cycle, stat, period) {
            return Ok(invalid());
        }
    }
    if !expected.is_empty() {
        return Ok(invalid());
    }
    Ok(
        json!({"valid":true,"generation":token.generation,"generatedAt":token.generated_at,"variants":4}),
    )
}

pub(super) fn mark_failure(
    path: &Path,
    scope: &str,
    prior: Option<Token>,
    started_at: i64,
    fence: Option<&crate::average_refresh::SeasonalFence<'_>>,
) -> Result<(), Failure> {
    let mut db = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    db.busy_timeout(Duration::from_secs(5))?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let guard = fence.map(|fence| fence.lock(path)).transpose()?;
    tx.execute_batch(SCHEMA)?;
    if token(&tx, scope)? == prior {
        tx.execute("INSERT INTO average_publication_state(scope,last_started_at,last_error)
            VALUES(?1,?2,'native average worker failed') ON CONFLICT(scope) DO UPDATE SET
            last_started_at=MAX(COALESCE(average_publication_state.last_started_at,0),?2),
            last_error=excluded.last_error WHERE COALESCE(average_publication_state.last_started_at,0)<=?2",
            params![scope,started_at])?;
    }
    if let Some(guard) = &guard {
        guard.verify()?;
    }
    tx.commit()?;
    Ok(())
}
pub(super) fn publish(path: &Path, batch: Batch) -> Result<Value, Failure> {
    publish_scoped(path, batch, None)
}
pub(super) fn publish_scoped(
    path: &Path,
    batch: Batch,
    fence: Option<&crate::average_refresh::SeasonalFence<'_>>,
) -> Result<Value, Failure> {
    if !path.is_file() {
        return Err("average publication requires an existing explicit SQLite database".into());
    }
    let entries = validate(&batch)?;
    let mut db = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    db.busy_timeout(Duration::from_secs(5))?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let guard = fence.map(|fence| fence.lock(path)).transpose()?;
    tx.execute_batch(SCHEMA)?;
    let scope = batch.scope.as_str();
    let current = token(&tx, scope)?;
    if current != batch.expected_current {
        return Err("average publication changed during calculation".into());
    }
    if current.is_some_and(|token| batch.generated_at < token.generated_at) {
        return Err("average publication completion precedes the serving generation".into());
    }
    let previous: Option<i64> = tx.query_row(
        "SELECT MAX(generation) FROM average_publication_payloads WHERE scope=?1",
        [scope],
        |row| row.get(0),
    )?;
    let generation = batch
        .generated_at
        .max(previous.unwrap_or(0).saturating_add(1));
    if !positive(generation) {
        return Err("average publication generation limit reached".into());
    }
    {
        let mut insert=tx.prepare_cached("INSERT INTO average_publication_payloads(scope,generation,variant,generated_at,payload_json)
            VALUES(?1,?2,?3,?4,?5)")?;
        for (variant, payload) in &entries {
            insert.execute(params![
                scope,
                generation,
                variant,
                batch.generated_at,
                payload
            ])?;
        }
    }
    tx.execute("INSERT INTO average_publication_current(scope,generation,generated_at) VALUES(?1,?2,?3)
        ON CONFLICT(scope) DO UPDATE SET generation=excluded.generation,generated_at=excluded.generated_at",
        params![scope,generation,batch.generated_at])?;
    tx.execute("INSERT INTO average_publication_state(scope,dirty_at,last_started_at,last_completed_at,last_duration_ms,last_error)
        VALUES(?1,NULL,?2,?3,?3-?2,NULL) ON CONFLICT(scope) DO UPDATE SET
        dirty_at=CASE WHEN average_publication_state.dirty_at<=?2 THEN NULL ELSE average_publication_state.dirty_at END,
        last_started_at=MAX(COALESCE(average_publication_state.last_started_at,0),?2),
        last_completed_at=excluded.last_completed_at,last_duration_ms=excluded.last_duration_ms,last_error=NULL",
        params![scope,batch.started_at,batch.generated_at])?;
    tx.execute("DELETE FROM average_publication_payloads WHERE scope=?1 AND generation NOT IN
        (SELECT generation FROM average_publication_payloads WHERE scope=?1 GROUP BY generation ORDER BY generation DESC LIMIT 2)",
        [scope])?;
    if let Some(guard) = &guard {
        guard.verify()?;
    }
    tx.commit()?;
    Ok(json!({"generation":generation,"generatedAt":batch.generated_at,"variants":entries.len()}))
}
pub(crate) fn run() -> i32 {
    let mut args = std::env::args_os().skip(2);
    let (Some(database), Some(input), None) = (args.next(), args.next(), args.next()) else {
        eprintln!("write-average-publication EXISTING_SQLITE BATCH_JSON");
        return 2;
    };
    let result = (|| -> Result<Value, Failure> {
        let input = Path::new(&input);
        if !input.is_file() {
            return Err("average publication requires a bounded staged batch file".into());
        }
        let file = std::fs::File::open(input)?;
        if file.metadata()?.len() > MAX_INPUT {
            return Err("average publication batch is too large".into());
        }
        let mut data = Vec::new();
        file.take(MAX_INPUT + 1).read_to_end(&mut data)?;
        if data.len() as u64 > MAX_INPUT {
            return Err("average publication batch is too large".into());
        }
        publish(Path::new(&database), serde_json::from_slice(&data)?)
    })();
    match result {
        Ok(v) => {
            println!("{v}");
            0
        }
        Err(e) => {
            eprintln!("average publication not committed: {e}");
            1
        }
    }
}
