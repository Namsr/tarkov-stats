//! Scheduled, opt-in publisher. Node owns schema setup, due checks and retries.
mod active;
mod average;
mod baseline;
pub(super) mod metric;

use super::{
    series::{METRICS, number},
    storage::{self, Row},
};
use metric::{Member, Metric};
use rusqlite::{Connection, OpenFlags, OptionalExtension, Params, TransactionBehavior, params};
use serde_json::{Map, Value, json};
use std::{error::Error, time::Duration};

type WriterResult<T> = Result<T, Box<dyn Error>>;

#[derive(Clone, Copy)]
struct Scope<'a> {
    mode: &'a str,
    cycle: &'a str,
}

const CURRENT: &str = "SELECT generation, generated_at FROM progression_population_current
    WHERE mode = ? AND cycle_id = ?";

fn each<E, F>(db: &Connection, sql: &str, params: impl Params, mut f: F) -> Result<(), E>
where
    E: From<rusqlite::Error>,
    F: FnMut(Row) -> Result<(), E>,
{
    let mut stmt = db.prepare(sql)?;
    let mut rows = stmt.query(params)?;
    while let Some(row) = rows.next()? {
        f(storage::row(row)?)?;
    }
    Ok(())
}

fn population_sql(sql: &str, alias: &str) -> String {
    sql.replace(&format!("AND {alias}.aid = ? "), "").replacen(
        "ORDER BY",
        &format!(
            "AND p.confirmed_banned = 0
          AND NOT EXISTS (SELECT 1 FROM excluded_players e WHERE e.aid = {alias}.aid)
          ORDER BY"
        ),
        1,
    )
}

const STATS_PROJECTION: &str = "CASE WHEN json_valid(s.stats_json) THEN
    CASE WHEN json_type(s.stats_json, '$.pvpStatsKnown') IS NULL THEN
      json_object('pmcKilledPmc', json_extract(s.stats_json, '$.pmcKilledPmc'), 'pmcKdRatio', json_extract(s.stats_json, '$.pmcKdRatio'))
    ELSE json_set(json_object('pmcKilledPmc', json_extract(s.stats_json, '$.pmcKilledPmc'), 'pmcKdRatio', json_extract(s.stats_json, '$.pmcKdRatio')),
      '$.pvpStatsKnown', json(s.stats_json -> '$.pvpStatsKnown')) END
    ELSE '{}' END AS stats_json";
const SNAPSHOT_SOURCE: &str = "SELECT * FROM temp.population_snapshots ORDER BY rowid";
const INTERVAL_SOURCE: &str = "SELECT * FROM temp.population_intervals ORDER BY rowid";
const SNAPSHOT_METRICS: usize = 4;

fn stage_timeline_sources(db: &Connection, scope: Scope<'_>) -> rusqlite::Result<()> {
    let snapshots = population_sql(storage::TIMELINE_SNAPSHOT_SQL, "s")
        .replace("s.stats_json", STATS_PROJECTION)
        .replace(
            "ORDER BY s.aid",
            "ORDER BY ((s.pmc_raids - 1) / 10 + 1), s.aid",
        );
    db.execute(
        &format!("CREATE TEMP TABLE population_snapshots AS {snapshots}"),
        params![scope.mode, scope.cycle],
    )?;

    let metrics = &METRICS[SNAPSHOT_METRICS..];
    let columns: Vec<_> = metrics.iter().map(|name| format!("{name} REAL")).collect();
    db.execute_batch(&format!(
        "CREATE TEMP TABLE population_intervals (
      aid INTEGER, point_id INTEGER, local_date TEXT, observed_at INTEGER, pmc_raids INTEGER,
      level INTEGER, series_id INTEGER, lifetime_hours REAL, elapsed_days REAL, {})",
        columns.join(", ")
    ))?;
    let placeholders = vec!["?"; 9 + metrics.len()].join(", ");
    let mut insert = db.prepare(&format!(
        "INSERT INTO temp.population_intervals VALUES ({placeholders})"
    ))?;
    let intervals = population_sql(storage::TIMELINE_INTERVAL_SQL, "i").replace(
        "ORDER BY i.aid",
        "ORDER BY ((to_s.pmc_raids - 1) / 10 + 1), i.aid",
    );
    let mut select = db.prepare(&intervals)?;
    let columns = [
        "aid",
        "point_id",
        "local_date",
        "observed_at",
        "pmc_raids",
        "level",
        "series_id",
        "lifetime_hours",
        "elapsed_days",
    ]
    .map(|name| select.column_index(name))
    .into_iter()
    .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut rows = select.query(params![scope.mode, scope.cycle])?;
    while let Some(row) = rows.next()? {
        let Some(rates) = metric::interval_rates(&storage::row(row)?, metrics) else {
            continue;
        };
        let mut values = columns
            .iter()
            .map(|&i| row.get::<_, rusqlite::types::Value>(i))
            .collect::<rusqlite::Result<Vec<_>>>()?;
        values.extend(rates.into_iter().map(rusqlite::types::Value::from));
        insert.execute(rusqlite::params_from_iter(values))?;
    }
    Ok(())
}

fn timeline_metrics(db: &Connection, scope: Scope<'_>) -> WriterResult<Map<String, Value>> {
    stage_timeline_sources(db, scope)?;
    let mut result = Map::new();
    // Temp tables retain SQLite's raid-bucket order. Scan one metric at a time
    // and retain only its open adaptive windows and completed chart points.
    for (index, name) in METRICS.iter().enumerate() {
        let rate = index >= SNAPSHOT_METRICS;
        let source = if rate {
            INTERVAL_SOURCE
        } else {
            SNAPSHOT_SOURCE
        };
        let mut metric = Metric::new(name, rate, true);
        each(db, source, [], |row| {
            let member = if rate {
                Member::interval(&row, name)
            } else {
                Member::snapshot(&row, name)
            };
            if let Some(member) = member {
                metric.add(member)?;
            }
            Ok::<(), Box<dyn Error>>(())
        })?;
        result.insert((*name).into(), metric.finish(None));
    }
    Ok(result)
}

fn build_payload(
    db: &Connection,
    scope: Scope<'_>,
    now: i64,
    aggregate: Option<i64>,
) -> WriterResult<(String, u64)> {
    let cycle = if scope.mode == "seasonal" {
        db.query_row(
            "SELECT starts_at FROM season_cycles WHERE mode = 'seasonal' AND cycle_id = ?",
            [scope.cycle],
            storage::row,
        )
        .optional()?
    } else {
        None
    };
    let starts_at = cycle.as_ref().and_then(|row| number(row, "starts_at"));
    let achievements = baseline::achievements(db, scope, starts_at)?;
    let eligible = achievements["eligibleN"].as_u64().unwrap_or(0);
    let mut payload = json!({
        "intervalMetricVersion": super::INTERVAL_METRIC_VERSION,
        "metrics": timeline_metrics(db, scope)?,
        "riskBaselines": baseline::risk(db, scope)?,
        "achievementBaseline": achievements,
        "progressionPercentiles": baseline::percentiles(db, scope)?,
        "average": average::build(db, scope, now, cycle.is_some(), aggregate.is_some())?,
    });
    if let Some(generation) = aggregate {
        payload["aggregateGeneration"] = generation.into();
        payload["achievementEligibleN"] = eligible.into();
    }
    Ok((serde_json::to_string(&payload)?, eligible))
}

const JS_INTEGERS: std::ops::RangeInclusive<i64> = -9_007_199_254_740_991..=9_007_199_254_740_991;

fn safe_integer(row: &rusqlite::Row<'_>, index: usize) -> rusqlite::Result<i64> {
    let number = row.get(index)?;
    if !JS_INTEGERS.contains(&number) {
        return Err(rusqlite::Error::IntegralValueOutOfRange(index, number));
    }
    Ok(number)
}

pub(crate) enum Publication {
    Published(Value),
    Superseded(Value),
}

impl Publication {
    fn current(self) -> Value {
        match self {
            Self::Published(current) | Self::Superseded(current) => current,
        }
    }
}

fn materialize(
    db: &mut Connection,
    scope: Scope<'_>,
    now: i64,
    active: Option<&active::Season>,
) -> WriterResult<Publication> {
    let read = db.transaction_with_behavior(TransactionBehavior::Deferred)?;
    if let Some(active) = active {
        active.check(&read)?;
    }
    let observed: Option<i64> = read
        .query_row(CURRENT, params![scope.mode, scope.cycle], |row| {
            safe_integer(row, 0)
        })
        .optional()?;
    let (payload, eligible) = build_payload(&read, scope, now, active.and_then(|s| s.aggregate))?;
    if active.is_some()
        && eligible == 0
        && let Some(previous) = observed
    {
        // Never replace a previously published ownership sample with unknown.
        // A first publication can still expose honest progression-only data.
        let had_baseline: bool = read.query_row(
            "SELECT CASE WHEN json_valid(payload) THEN COALESCE(json_type(payload,'$.achievementBaseline')='object',0) ELSE 0 END
             FROM progression_population_generations WHERE mode=? AND cycle_id=? AND generation=?",
            params![scope.mode,scope.cycle,previous], |r| r.get(0))?;
        if had_baseline {
            return Err(
                "refusing to replace the last Seasonal achievement baseline with unknown data"
                    .into(),
            );
        }
    }
    read.commit()?;
    let mut result = promote_checked(db, scope, now, observed, &payload, active)?;
    if active.is_some()
        && let Publication::Published(current) = &mut result
    {
        current["achievementEligibleN"] = json!(eligible);
    }
    Ok(result)
}

fn promote_checked(
    db: &mut Connection,
    scope: Scope<'_>,
    now: i64,
    observed: Option<i64>,
    payload: &str,
    active: Option<&active::Season>,
) -> WriterResult<Publication> {
    // Read lock is gone before reserving the main writer. Allocate a generation
    // under that writer, then promote only if the observed generation is still
    // current or this run has a newer timestamp.
    let write = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if let Some(active) = active {
        active.check(&write)?;
        let current: Option<i64> = write
            .query_row(CURRENT, params![scope.mode, scope.cycle], |r| r.get(0))
            .optional()?;
        if observed != current {
            return Err("seasonal population was superseded".into());
        }
    }
    let generation: i64 = write.query_row(
        "INSERT INTO progression_population_generations
      (mode, cycle_id, generation, generated_at, payload) VALUES (?1, ?2,
        MAX(?3, COALESCE((SELECT MAX(generation) + 1 FROM progression_population_generations
          WHERE mode = ?1 AND cycle_id = ?2), 1)), ?3, ?4) RETURNING generation",
        params![scope.mode, scope.cycle, now, payload],
        |row| safe_integer(row, 0),
    )?;
    let advanced = write.execute("INSERT INTO progression_population_current (mode, cycle_id, generation, generated_at)
      VALUES (?1, ?2, ?3, ?4) ON CONFLICT(mode, cycle_id) DO UPDATE SET
        generation = excluded.generation, generated_at = excluded.generated_at
        WHERE progression_population_current.generation IS ?5 OR excluded.generated_at > progression_population_current.generated_at",
      params![scope.mode, scope.cycle, generation, now, observed])?;
    if active.is_some() && advanced != 1 {
        return Err("seasonal population not promoted".into());
    }
    write.execute("DELETE FROM progression_population_generations WHERE mode = ?1 AND cycle_id = ?2
      AND generation != (SELECT generation FROM progression_population_current WHERE mode = ?1 AND cycle_id = ?2)
      AND generation NOT IN (SELECT generation FROM progression_population_generations
        WHERE mode = ?1 AND cycle_id = ?2 AND generation !=
          (SELECT generation FROM progression_population_current WHERE mode = ?1 AND cycle_id = ?2)
        ORDER BY generation DESC LIMIT 1)",
      params![scope.mode, scope.cycle])?;
    let current = write.query_row(CURRENT, params![scope.mode, scope.cycle], |row| {
        Ok(json!({"generation": safe_integer(row, 0)?, "generatedAt": safe_integer(row, 1)?}))
    })?;
    if active.is_some()
        && (current["generation"].as_i64() != Some(generation)
            || current["generatedAt"].as_i64() != Some(now))
    {
        return Err("Seasonal population receipt does not match the promoted generation".into());
    }
    write.commit()?;
    Ok(if advanced == 0 {
        Publication::Superseded(current)
    } else {
        Publication::Published(current)
    })
}

pub fn run(args: &[String]) -> WriterResult<Value> {
    if let [path, mode, cycle, now, flag] = args {
        if flag == "--active-season" {
            return active::publish(path, mode, cycle, now);
        }
        if flag == "--check-current" {
            return active::check_current(path, mode, cycle, now);
        }
    }
    run_with_receipt(args).map(Publication::current)
}

pub(crate) fn run_with_receipt(args: &[String]) -> WriterResult<Publication> {
    let [path, mode, cycle, now] = args else {
        return Err("usage: materialize-progression-population DATABASE MODE CYCLE NOW_MS".into());
    };
    if !matches!(mode.as_str(), "regular" | "pve" | "seasonal") || cycle.is_empty() {
        return Err("invalid progression population scope".into());
    }
    let now = now.parse::<i64>()?;
    if !JS_INTEGERS.contains(&now) {
        return Err("invalid progression population timestamp".into());
    }
    let mut db = open(path)?;
    materialize(&mut db, Scope { mode, cycle }, now, None)
}

fn open(path: &str) -> WriterResult<Connection> {
    let db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
    db.busy_timeout(Duration::from_millis(250))?;
    db.pragma_update(None, "foreign_keys", true)?;
    // Bound process memory even if the bundled SQLite defaults to in-memory temp tables.
    db.pragma_update(None, "temp_store", "FILE")?;
    Ok(db)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn promote(
        db: &mut Connection,
        scope: Scope<'_>,
        now: i64,
        observed: Option<i64>,
        payload: &str,
    ) -> WriterResult<Publication> {
        promote_checked(db, scope, now, observed, payload, None)
    }

    #[test]
    fn promotion_retains_the_current_and_previous_generation_after_a_race() -> WriterResult<()> {
        let mut db = Connection::open_in_memory()?;
        db.execute_batch(
            "CREATE TABLE progression_population_generations (
                mode TEXT, cycle_id TEXT, generation INTEGER, generated_at INTEGER, payload TEXT,
                PRIMARY KEY (mode, cycle_id, generation));
             CREATE TABLE progression_population_current (
                mode TEXT, cycle_id TEXT, generation INTEGER, generated_at INTEGER,
                PRIMARY KEY (mode, cycle_id));",
        )?;
        let scope = Scope {
            mode: "regular",
            cycle: "persistent",
        };
        let initial = promote(&mut db, scope, 100, None, "initial")?;
        assert!(matches!(&initial, Publication::Published(_)));
        assert_eq!(
            initial.current(),
            json!({"generation": 100, "generatedAt": 100})
        );
        let newer = promote(&mut db, scope, 200, Some(100), "newer")?;
        let stale = promote(&mut db, scope, 150, Some(100), "stale")?;
        assert!(matches!(&newer, Publication::Published(_)));
        assert!(matches!(&stale, Publication::Superseded(_)));
        assert_eq!(stale.current(), newer.current());
        let retained = |db: &Connection| -> rusqlite::Result<Vec<String>> {
            db.prepare(
                "SELECT payload FROM progression_population_generations ORDER BY generation",
            )?
            .query_map([], |row| row.get(0))?
            .collect()
        };
        assert_eq!(retained(&db)?, ["newer", "stale"]);

        let rollback = promote(&mut db, scope, 99, Some(200), "rollback")?;
        assert!(matches!(&rollback, Publication::Published(_)));
        assert_eq!(
            rollback.current(),
            json!({"generation": 202, "generatedAt": 99})
        );
        assert_eq!(retained(&db)?, ["stale", "rollback"]);

        let max = *JS_INTEGERS.end();
        promote(&mut db, scope, max, Some(202), "last")?;
        assert!(promote(&mut db, scope, 100, Some(max), "overflow").is_err());
        assert_eq!(retained(&db)?, ["rollback", "last"]);
        Ok(())
    }
}
