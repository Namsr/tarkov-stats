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
pub(super) fn publish(path: &Path, worker: &Path, mode: Mode) -> Result<Value, Failure> {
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
    let legacy = value.is_null();
    let value = if legacy {
        let read = db.transaction()?;
        let estimate = legacy_value(&read, mode)?;
        read.commit()?;
        estimate
    } else {
        value
    };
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
        json!({"mode":mode.name(),"generation":generation,"generatedAt":at,"total":total,"achievements":count,"calculation":if legacy{"native-sqlite-legacy"}else{"native-worker"}}),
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
