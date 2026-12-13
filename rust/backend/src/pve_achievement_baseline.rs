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

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Pve,
    Regular,
}
impl Mode {
    fn name(self) -> &'static str {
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
fn check(value: Value, mode: Mode) -> Result<(i64, String, usize), Failure> {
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
fn token(db: &Connection, mode: Mode) -> rusqlite::Result<Option<(i64, i64)>> {
    db.query_row(
        "SELECT generation,generated_at FROM achievement_baseline_publications WHERE mode=?1",
        [mode.name()],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )
    .optional()
}
fn publish(path: &Path, worker: &Path, mode: Mode) -> Result<Value, Failure> {
    if !path.is_file() {
        return Err("achievement publication requires an existing SQLite file".into());
    }
    let mut db = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    db.busy_timeout(Duration::from_secs(5))?;
    let table=db.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='achievement_baseline_publications' AND type='table')",
        [],|r|r.get::<_,bool>(0))?;
    let prior = if table { token(&db, mode)? } else { None };
    let source_version = if mode == Mode::Regular {
        Some(db.pragma_query_value(None, "data_version", |r| r.get::<_, i64>(0))?)
    } else {
        None
    };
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
    let (total, achievements, count) = check(value, mode)?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if let Some(version) = source_version
        && tx.pragma_query_value(None, "data_version", |r| r.get::<_, i64>(0))? != version
    {
        return Err("Regular achievement source changed during calculation".into());
    }
    tx.execute_batch(SCHEMA)?;
    if token(&tx, mode)? != prior {
        return Err("achievement baseline changed during calculation".into());
    }
    let (prior_generation, prior_time) = prior.unwrap_or_default();
    let at = crate::now_ms().max(prior_time);
    let generation = at.max(prior_generation.saturating_add(1));
    if !(1..=MAX_SAFE).contains(&generation) {
        return Err("achievement baseline generation limit reached".into());
    }
    if mode == Mode::Regular {
        let owners = crate::regular_risk_owner_publish::stage(&tx, at)?;
        if owners["total"].as_i64() != Some(total) {
            return Err(
                "Regular achievement and risk references observed different populations".into(),
            );
        }
    }
    tx.execute("INSERT INTO achievement_baseline_publications(mode,generation,generated_at,total,achievements_json)
        VALUES(?1,?2,?3,?4,?5) ON CONFLICT(mode) DO UPDATE SET generation=excluded.generation,
        generated_at=excluded.generated_at,total=excluded.total,achievements_json=excluded.achievements_json",
        params![mode.name(),generation,at,total,achievements])?;
    tx.commit()?;
    Ok(
        json!({"mode":mode.name(),"generation":generation,"generatedAt":at,"total":total,"achievements":count}),
    )
}
pub(crate) fn run(regular: bool) -> i32 {
    let mode = if regular { Mode::Regular } else { Mode::Pve };
    let mut args = std::env::args_os().skip(2);
    let (Some(path), Some(worker), None) = (args.next(), args.next(), args.next()) else {
        eprintln!(
            "publish-{}-achievement-baseline EXISTING_PLAYERS_SQLITE RUST_WORKER",
            mode.name()
        );
        return 2;
    };
    match publish(Path::new(&path), Path::new(&worker), mode) {
        Ok(v) => {
            println!("{v}");
            0
        }
        Err(e) => {
            eprintln!("{} achievement baseline not published: {e}", mode.name());
            1
        }
    }
}
