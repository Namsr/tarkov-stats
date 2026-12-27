//! Strict single-cycle entry point for the active Seasonal collector. No schema
//! initialization and no enumeration of scopes, in particular no archive writes.
use super::{CURRENT, JS_INTEGERS, Publication, Scope, WriterResult, materialize, open};
use crate::progression_aggregates::{AggregatePublication, refresh_checked_season};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};
use std::path::Path;

pub(super) struct Season<'a> {
    cycle: &'a str,
    catalog: String,
    start: i64,
    now: i64,
    pub(super) aggregate: Option<i64>,
}

impl Season<'_> {
    fn identity(&self, db: &Connection) -> WriterResult<()> {
        // Re-check on the same connection/transaction as every promotion. A
        // collector started before a rollover must not update a closed cycle.
        let live = crate::now_ms();
        let valid: bool = db.query_row(
            "SELECT EXISTS(SELECT 1 FROM season_cycles s
              JOIN seasonal_modifier_catalogs m ON m.cycle_id=s.cycle_id
              WHERE s.mode='seasonal' AND s.cycle_id=?1 AND s.enabled=1
                AND s.starts_at=?2 AND m.source_id=?3 AND m.starts_at<=s.starts_at
                AND m.ends_at=s.ends_at AND s.starts_at<=MIN(?4,?5) AND s.ends_at>MAX(?4,?5)
                AND NOT EXISTS(SELECT 1 FROM season_cycles other WHERE other.mode='seasonal'
                  AND other.enabled=1 AND other.cycle_id<>s.cycle_id
                  AND other.starts_at>=s.starts_at AND other.starts_at<=?5))",
            params![self.cycle, self.start, self.catalog, self.now, live],
            |r| r.get(0),
        )?;
        if !valid {
            return Err("configured Seasonal cycle/catalog is no longer active".into());
        }
        Ok(())
    }
    pub(super) fn check(&self, db: &Connection) -> WriterResult<()> {
        self.identity(db)?;
        let source: bool = db.query_row(
            "SELECT EXISTS(SELECT 1 FROM player_profiles p
             WHERE p.mode='seasonal' AND p.cycle_id=? AND p.confirmed_banned=0
               AND NOT EXISTS(SELECT 1 FROM excluded_players e WHERE e.aid=p.aid)
               AND EXISTS(SELECT 1 FROM progression_snapshots s
                 WHERE s.mode=p.mode AND s.cycle_id=p.cycle_id AND s.aid=p.aid))",
            [self.cycle],
            |r| r.get(0),
        )?;
        if !source {
            return Err("no eligible Seasonal progression snapshots".into());
        }
        let at: Option<i64> = db
            .query_row(CURRENT, ["seasonal", self.cycle], |r| r.get(1))
            .optional()?;
        if at.is_some_and(|at| at >= self.now) {
            return Err("Seasonal population timestamp is not newer".into());
        }
        if let Some(expected) = self.aggregate {
            let actual: Option<i64> = db.query_row(
                "SELECT generation FROM progression_materializations WHERE mode='seasonal' AND cycle_id=?",
                [self.cycle], |r| r.get(0)).optional()?;
            if actual != Some(expected) {
                return Err("Seasonal aggregates were superseded".into());
            }
        }
        Ok(())
    }
}

fn configured<'a>(mode: &str, cycle: &'a str, now: &str) -> WriterResult<Season<'a>> {
    let now = now.parse::<i64>()?;
    let cfg = crate::config::Config::from_env();
    if mode != "seasonal"
        || !JS_INTEGERS.contains(&now)
        || now > crate::now_ms()
        || cfg.active_leaderboard_cycle(now) != Some(cycle)
        || cfg.active_leaderboard_cycle(crate::now_ms()) != Some(cycle)
    {
        return Err("expected the configured, active Seasonal cycle".into());
    }
    let catalog = std::env::var("SEASONAL_CATALOG_ID")
        .ok()
        .filter(|id| !id.is_empty())
        .ok_or("missing Seasonal catalog identity")?;
    Ok(Season {
        cycle,
        start: cfg.leaderboard_starts(),
        now,
        catalog,
        aggregate: None,
    })
}

pub(super) fn publish(path: &str, mode: &str, cycle: &str, now: &str) -> WriterResult<Value> {
    let mut scope = configured(mode, cycle, now)?;
    let now = scope.now;
    let aggregate = match refresh_checked_season(Path::new(path), cycle, |db| scope.check(db))? {
        AggregatePublication::Published(n) => n,
        AggregatePublication::Superseded(_) => {
            return Err("Seasonal aggregates were superseded".into());
        }
    };
    scope.aggregate = Some(aggregate);
    let mut db = open(path)?;
    let Publication::Published(current) =
        materialize(&mut db, Scope { mode, cycle }, now, Some(&scope))?
    else {
        return Err("Seasonal population was superseded".into());
    };
    Ok(
        json!({"mode":mode,"cycleId":cycle,"generation":current["generation"],
              "generatedAt":current["generatedAt"],"aggregateGeneration":aggregate,"achievementEligibleN":current["achievementEligibleN"]}),
    )
}

/// Read the same projections as the real API without writing a cache, opening
/// HTTP, or rebuilding any statistics. The identity and payload share one RO transaction.
pub(super) fn check_current(path: &str, mode: &str, cycle: &str, now: &str) -> WriterResult<Value> {
    use crate::{achievements, progression};
    let scope = configured(mode, cycle, now)?;
    let invalid = || json!({"valid":false});
    let mut db = Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    db.busy_timeout(std::time::Duration::from_millis(250))?;
    let read = db.transaction()?;
    scope.identity(&read)?;
    const VALIDATED_POINTER: &str = "SELECT g.generation,g.generated_at,
           CASE WHEN json_valid(g.payload) THEN
             CASE WHEN json_type(g.payload,'$.achievementEligibleN')='integer' THEN json_extract(g.payload,'$.achievementEligibleN') END END,
           CASE WHEN json_valid(g.payload) THEN json_type(g.payload,'$.achievementBaseline') END,
           m.generation
         FROM progression_population_current c JOIN progression_population_generations g USING(mode,cycle_id,generation)
         JOIN progression_materializations m USING(mode,cycle_id)
         WHERE c.mode='seasonal' AND c.cycle_id=?1 AND c.generated_at=g.generated_at
           AND typeof(g.generation)='integer' AND g.generation BETWEEN 1 AND 9007199254740991
           AND typeof(g.generated_at)='integer' AND g.generated_at BETWEEN ?2 AND ?3
           AND m.generation>0 AND CASE WHEN json_valid(g.payload) THEN
             json_type(g.payload,'$.aggregateGeneration')='integer'
             AND json_extract(g.payload,'$.aggregateGeneration')=m.generation
             AND json_extract(g.payload,'$.intervalMetricVersion')=?4
             AND json_type(g.payload,'$.metrics')='object'
             AND NOT EXISTS(SELECT 1 FROM json_each(?5) metric WHERE
                json_type(g.payload,'$.metrics.'||metric.value||'.overall') IS NOT 'array' OR
                json_type(g.payload,'$.metrics.'||metric.value||'.byHours') IS NOT 'array')
             AND json_type(g.payload,'$.riskBaselines')='array' AND json_array_length(g.payload,'$.riskBaselines')=?6
             AND json_type(g.payload,'$.progressionPercentiles')='object' ELSE 0 END";
    let row = read
        .query_row(
            VALIDATED_POINTER,
            params![
                cycle,
                scope.start,
                scope.now,
                super::super::INTERVAL_METRIC_VERSION,
                serde_json::to_string(super::super::series::METRICS)?,
                super::super::static_risk::BANDS.len() as i64
            ],
            |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, Option<i64>>(2)?,
                    r.get::<_, Option<String>>(3)?,
                    r.get::<_, i64>(4)?,
                ))
            },
        )
        .optional()?;
    let Some((generation, at, Some(n), baseline_type, aggregate)) = row else {
        return Ok(invalid());
    };
    let Some(average) = progression::read_from(&read, mode, cycle, scope.now) else {
        return Ok(invalid());
    };
    let series = &average.value["series"];
    if average.generated_at != at as f64
        || average.value["population"]["n"].as_u64().is_none()
        || !["cumulative", "tempo", "form"].iter().all(|&kind| {
            let part = &series[kind];
            part["kind"].as_str() == Some(kind)
                && part["n"].as_u64().is_some()
                && part["overall"].as_array().is_some_and(|points| {
                    points.iter().all(|p| {
                        p["n"].as_u64().is_some_and(|v| v > 0)
                            && p["value"].is_number()
                            && p["p25"].is_number()
                            && p["p75"].is_number()
                    })
                })
        })
    {
        return Ok(invalid());
    }
    // Only an explicitly marked partial is valid. A missing/corrupt baseline is not "no sample".
    if n != 0 || baseline_type.as_deref() != Some("null") {
        let Some(b) = progression::read_achievement_baseline_from(&read, cycle, scope.now) else {
            return Ok(invalid());
        };
        if n < 1
            || b["total"].as_f64() != Some(n as f64)
            || !achievements::valid_baseline(
                &b,
                &json!({"kind":"achievement_baseline","mode":"seasonal"}),
            )
            || !b["rows"].as_array().is_some_and(|rows| {
                rows.iter().all(|r| {
                    let Some(owners) = r["owners"].as_f64() else {
                        return false;
                    };
                    owners.fract() == 0.0
                        && owners > 0.0
                        && owners <= n as f64
                        && r["samplePct"]
                            .as_f64()
                            .is_some_and(|pct| (pct - owners / n as f64 * 100.0).abs() < 1e-8)
                })
            })
        {
            return Ok(invalid());
        }
    }
    Ok(
        json!({"valid":true,"mode":mode,"cycleId":cycle,"generation":generation,"generatedAt":at,
              "aggregateGeneration":aggregate,"achievementEligibleN":n}),
    )
}
