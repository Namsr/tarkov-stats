use rusqlite::{
    Connection, Error, ErrorCode, OpenFlags, OptionalExtension, Result, Row, ToSql, params,
};

use std::{collections::HashMap, env, path::Path, time::Duration};

const SCORE_VERSION: i64 = 1;
const BUCKET_SQL: &str = "((pmc_raids - 1) / 10 + 1) * 10";
const SNAPSHOT_BUCKET_SCOPE: &str = "AND i.to_snapshot_id IN (
    SELECT id FROM progression_snapshots WHERE mode = ? AND cycle_id = ?
      AND ((pmc_raids - 1) / 10 + 1) * 10 = ?)";

const INTERVAL_SOURCE: &str = "SELECT i.id, i.aid, i.local_date, i.ended_at, i.elapsed_days,
    i.experience, i.pmc_raids, i.pmc_survived, i.pmc_deaths, i.pmc_kills, i.killed_pmc,
    i.confidence, s.pmc_raids AS dimension_raids,
    COALESCE(
      CASE
        WHEN json_extract(s.stats_json, '$.pmcKilledPmc') IS NOT NULL
          AND json_extract(from_s.stats_json, '$.pmcKilledPmc') IS NOT NULL
          THEN json_extract(s.stats_json, '$.pmcKilledPmc') - json_extract(from_s.stats_json, '$.pmcKilledPmc')
        WHEN json_extract(s.stats_json, '$.pmcKdRatio') IS NOT NULL
          AND json_extract(from_s.stats_json, '$.pmcKdRatio') IS NOT NULL
          AND COALESCE(json_extract(s.stats_json, '$.pvpStatsKnown'), 1) != 0
          AND COALESCE(json_extract(from_s.stats_json, '$.pvpStatsKnown'), 1) != 0
          THEN json_extract(s.stats_json, '$.pmcKdRatio') * s.pmc_deaths
            - json_extract(from_s.stats_json, '$.pmcKdRatio') * from_s.pmc_deaths
        ELSE NULL
      END,
      i.killed_pmc
    ) AS pmc_killed_pmc
    FROM progression_intervals i JOIN player_profiles p
      ON p.mode = i.mode AND p.cycle_id = i.cycle_id AND p.aid = i.aid AND p.confirmed_banned = 0
    JOIN progression_snapshots s ON s.id = i.to_snapshot_id
    JOIN progression_snapshots from_s ON from_s.id = i.from_snapshot_id
    WHERE i.mode = ? AND i.cycle_id = ? AND i.status = 'valid'";

const CUMULATIVE_SOURCE: &str = "WITH ranked AS (
      SELECT s.id, s.aid, s.local_date, s.experience, s.pmc_raids, s.profile_updated_at,
        ROW_NUMBER() OVER (
          PARTITION BY s.aid, ((s.pmc_raids - 1) / 10 + 1)
          ORDER BY s.profile_updated_at DESC, s.id DESC
        ) rank
      FROM progression_snapshots s WHERE s.mode = ? AND s.cycle_id = ? AND s.pmc_raids > 0
        AND s.pmc_raids > (? - 10) AND s.pmc_raids <= ?
    ) SELECT r.aid, r.local_date, r.experience, r.pmc_raids, r.profile_updated_at
    FROM ranked r JOIN player_profiles p ON p.mode = ? AND p.cycle_id = ? AND p.aid = r.aid
      AND p.confirmed_banned = 0 WHERE r.rank = 1
    ";

const UNCHANGED_INTERVAL: &str = "EXISTS (SELECT 1 FROM progression_interval_state old WHERE old.id = i.id
    AND (i.mode, i.cycle_id, i.aid, i.from_snapshot_id, i.to_snapshot_id, i.ended_at, i.local_date, i.elapsed_days, i.status, i.experience, i.pmc_raids, i.scav_raids, i.pmc_survived, i.pmc_deaths, i.pmc_kills, i.killed_pmc, i.confidence)
      IS (old.mode, old.cycle_id, old.aid, old.from_snapshot_id, old.to_snapshot_id, old.ended_at, old.local_date, old.elapsed_days, old.status, old.experience, old.pmc_raids, old.scav_raids, old.pmc_survived, old.pmc_deaths, old.pmc_kills, old.killed_pmc, old.confidence)
    AND old.source_revision = COALESCE((SELECT r.revision FROM progression_personal_revisions r
      WHERE r.mode = i.mode AND r.cycle_id = i.cycle_id AND r.aid = i.aid), 0))";

type Metrics = [f64; 9];
const TEMPO_WEIGHTS: [f64; 4] = [0.55, 0.15, 0.15, 0.15];
const FORM_WEIGHTS: [f64; 5] = [0.25, 0.25, 0.15, 0.25, 0.1];

struct Point {
    aid: i64,
    date: String,
    value: f64,
    raids: f64,
    confidence: f64,
    freshness: i64,
}

struct Interval {
    id: i64,
    point: Point,
    metrics: Option<Metrics>,
}

impl Interval {
    fn read(row: &Row<'_>) -> Result<Self> {
        let raids: f64 = row.get("pmc_raids")?;
        let metrics = if raids.is_finite() && raids > 0.0 {
            let days: f64 = row.get("elapsed_days")?;
            let deaths: f64 = row.get("pmc_deaths")?;
            let exact: Option<f64> = row.get("pmc_killed_pmc")?;
            let pvp = match exact.filter(|value| value.is_finite()) {
                Some(value) => value,
                None => row.get::<_, f64>("killed_pmc")?.max(0.0),
            };
            let non_pmc = (row.get::<_, f64>("pmc_kills")? - pvp).max(0.0);
            let kd = |kills| if deaths == 0.0 { kills } else { kills / deaths };
            Some([
                row.get::<_, f64>("experience")? / days,
                raids / days,
                pvp / days,
                non_pmc / days,
                row.get::<_, f64>("pmc_survived")? / raids,
                kd(pvp),
                kd(non_pmc),
                pvp / raids,
                non_pmc / raids,
            ])
        } else {
            None
        };
        Ok(Self {
            id: row.get("id")?,
            point: Point {
                aid: row.get("aid")?,
                date: row.get("local_date")?,
                value: 0.0,
                raids: row.get("dimension_raids")?,
                confidence: row.get("confidence")?,
                freshness: row.get("ended_at")?,
            },
            metrics,
        })
    }
}

struct Scorer([Vec<f64>; 9]);

impl Scorer {
    fn new(rows: &[Interval]) -> Self {
        Self(std::array::from_fn(|index| {
            let mut values: Vec<_> = rows
                .iter()
                .filter_map(|row| row.metrics.map(|metrics| metrics[index]))
                .filter(|value| value.is_finite())
                .collect();
            values.sort_unstable_by(|a, b| a.partial_cmp(b).unwrap());
            values
        }))
    }

    fn score(&self, metrics: &Metrics) -> Result<(f64, f64)> {
        let mut ranks = [0.0; 9];
        for (i, (&value, population)) in metrics.iter().zip(&self.0).enumerate() {
            if !value.is_finite() {
                return Err(Error::ToSqlConversionFailure(
                    "score input must be finite".into(),
                ));
            }
            ranks[i] = percentile_rank(population, value);
        }
        Ok((
            weighted_score(&ranks[..4], &TEMPO_WEIGHTS),
            weighted_score(&ranks[4..], &FORM_WEIGHTS),
        ))
    }
}

fn percentile_rank(population: &[f64], value: f64) -> f64 {
    if population.len() <= 1 {
        return 50.0;
    }
    let below = population.partition_point(|member| *member < value);
    let equal = population.partition_point(|member| *member <= value) - below;
    let rank = below as f64 + equal.saturating_sub(1) as f64 / 2.0;
    (rank / (population.len() - 1) as f64 * 100.0).clamp(0.0, 100.0)
}

fn weighted_score(ranks: &[f64], weights: &[f64]) -> f64 {
    let total = ranks
        .iter()
        .zip(weights)
        .fold(0.0, |sum, (rank, weight)| sum + rank * weight);
    (total * 1e12).round() / 1e12
}

fn quantile(sorted: &[f64], probability: f64) -> f64 {
    let position = (sorted.len() - 1) as f64 * probability;
    let lower = position.floor() as usize;
    let delta = sorted
        .get(lower + 1)
        .map_or(0.0, |upper| upper - sorted[lower]);
    sorted[lower] + delta * (position - lower as f64)
}

#[derive(Clone, Copy)]
struct Scope<'a> {
    mode: &'a str,
    cycle: &'a str,
    bucket: Option<f64>,
}

// Keep the order in which each player first appears. The JS confidence sum
// depends on the order in which the points are added.
fn keep_latest<T>(
    items: &mut Vec<T>,
    indices: &mut HashMap<i64, usize>,
    aid: i64,
    item: T,
    is_newer: impl FnOnce(&T, &T) -> bool,
) {
    match indices.entry(aid) {
        std::collections::hash_map::Entry::Occupied(entry) => {
            let current = &mut items[*entry.get()];
            if is_newer(&item, current) {
                *current = item;
            }
        }
        std::collections::hash_map::Entry::Vacant(entry) => {
            entry.insert(items.len());
            items.push(item);
        }
    }
}

fn stage_aggregates(
    insert: &mut rusqlite::Statement<'_>,
    scope: Scope<'_>,
    kind: &str,
    points: impl IntoIterator<Item = Result<Point>>,
) -> Result<usize> {
    let mut groups: Vec<(f64, Vec<Point>, HashMap<i64, usize>)> = Vec::new();
    for point in points {
        let point = point?;
        let bucket = (point.raids / 10.0).ceil() * 10.0;
        if bucket > 0.0 {
            let index = groups
                .iter()
                .position(|group| group.0 == bucket)
                .unwrap_or_else(|| {
                    groups.push((bucket, Vec::new(), HashMap::new()));
                    groups.len() - 1
                });
            let (_, members, indices) = &mut groups[index];
            keep_latest(members, indices, point.aid, point, |new, old| {
                new.freshness > old.freshness
            });
        }
    }
    let mut count = 0;
    for (bucket, points, _) in groups {
        let mut values: Vec<_> = points
            .iter()
            .map(|point| point.value)
            .filter(|value| value.is_finite())
            .collect();
        if values.is_empty() {
            continue;
        }
        values.sort_unstable_by(|a, b| a.partial_cmp(b).unwrap());
        let trim = (values.len() as f64 * 0.05).floor() as usize;
        let kept = &values[trim..values.len() - trim];
        let mean = kept.iter().fold(0.0, |sum, value| sum + value) / kept.len() as f64;
        let n = points.len();
        let confidence = points.iter().fold(0.0, |sum, point| sum + point.confidence) / n as f64
            * (n as f64 / 30.0).min(1.0);
        let local_date = points
            .iter()
            .map(|point| point.date.as_str())
            .max()
            .unwrap();
        let freshness = points.iter().map(|point| point.freshness).max().unwrap();
        count += insert.execute(params![
            scope.mode,
            scope.cycle,
            local_date,
            kind,
            bucket - 10.0,
            bucket,
            mean,
            quantile(&values, 0.25),
            quantile(&values, 0.75),
            n as i64,
            confidence,
            freshness,
            SCORE_VERSION
        ])?;
    }
    Ok(count)
}

struct Refresh {
    intervals: usize,
    aggregates: usize,
    generation: i64,
}

fn stage(db: &Connection, scope: Scope<'_>, active: bool) -> Result<Refresh> {
    let Scope {
        mode,
        cycle,
        bucket,
    } = scope;
    db.execute_batch(
        "CREATE TEMP TABLE progression_score_stage (id INTEGER PRIMARY KEY, tempo REAL, form REAL, sample_n INTEGER);
         CREATE TEMP TABLE progression_aggregate_stage AS SELECT * FROM daily_aggregates WHERE 0;",
    )?;
    let generation = current_generation(db, scope)?.unwrap_or(0);
    let (condition, args): (&str, &[&dyn ToSql]) = match bucket {
        None => ("", &[&mode, &cycle]),
        Some(0.0) => ("AND 0", &[&mode, &cycle]),
        Some(ref value) => (
            SNAPSHOT_BUCKET_SCOPE,
            &[&mode, &cycle, &mode, &cycle, value],
        ),
    };
    db.execute(
        &format!("CREATE TEMP TABLE progression_interval_state AS SELECT i.*,
          COALESCE(r.revision, 0) AS source_revision FROM progression_intervals i
          LEFT JOIN progression_personal_revisions r ON r.mode = i.mode AND r.cycle_id = i.cycle_id AND r.aid = i.aid
          WHERE i.mode = ? AND i.cycle_id = ? {condition}"),
        args,
    )?;
    db.execute_batch(
        "CREATE UNIQUE INDEX progression_interval_state_id ON progression_interval_state(id)",
    )?;

    let exclude = if active {
        "AND NOT EXISTS (SELECT 1 FROM excluded_players e WHERE e.aid=p.aid)"
    } else {
        ""
    };
    let (buckets, query) = match bucket {
        Some(0.0) => return Ok(Refresh { intervals: 0, aggregates: 0, generation }),
        Some(value) => (vec![value], format!("{INTERVAL_SOURCE} {exclude}
          AND ((s.pmc_raids - 1) / 10 + 1) * 10 = ? ORDER BY dimension_raids, i.aid, i.ended_at, i.id")),
        None => {
            db.execute(&format!("CREATE TEMP TABLE progression_interval_source AS
              SELECT source.*, ((dimension_raids - 1) / 10 + 1) * 10 AS bucket FROM ({INTERVAL_SOURCE} {exclude}) source"),
              params![mode, cycle])?;
            db.execute_batch("CREATE INDEX progression_interval_source_bucket
              ON progression_interval_source (bucket, dimension_raids, aid, ended_at, id)")?;
            let buckets = db.prepare(&format!("SELECT DISTINCT {BUCKET_SQL} AS bucket
                FROM progression_snapshots WHERE mode = ? AND cycle_id = ? ORDER BY bucket"))?
                .query_map(params![mode, cycle], |row| row.get(0))?
                .collect::<Result<Vec<f64>>>()?;
            (buckets, "SELECT * FROM progression_interval_source WHERE bucket = ?
                       ORDER BY dimension_raids, aid, ended_at, id".into())
        }
    };
    let mut intervals = 0;
    let mut aggregates = 0;
    let mut query = db.prepare(&query)?;
    let mut score_stage = db.prepare("INSERT INTO progression_score_stage VALUES (?, ?, ?, ?)")?;
    let mut aggregate_stage = db.prepare(
        "INSERT INTO progression_aggregate_stage
        VALUES (?, ?, ?, ?, 'pmc_raids', ?, ?, ?, ?, ?, ?, ?, ?, ?)",
    )?;
    let mut cumulative = db.prepare(&format!(
        "{CUMULATIVE_SOURCE} {exclude} ORDER BY r.pmc_raids, r.aid"
    ))?;
    for value in buckets {
        let args: &[&dyn ToSql] = if bucket.is_none() {
            &[&value]
        } else {
            &[&mode, &cycle, &value]
        };
        let mut latest = Vec::new();
        let mut indices = HashMap::new();
        for row in query.query_map(args, Interval::read)? {
            let row = row?;
            if row.metrics.is_some() {
                keep_latest(&mut latest, &mut indices, row.point.aid, row, |new, old| {
                    (new.point.freshness, new.id) > (old.point.freshness, old.id)
                });
            }
        }
        drop(indices);
        let scorer = Scorer::new(&latest);
        let updates = latest
            .iter()
            .map(|row| scorer.score(row.metrics.as_ref().unwrap()))
            .collect::<Result<Vec<_>>>()?;
        aggregates += stage_aggregates(
            &mut aggregate_stage,
            scope,
            "cumulative",
            cumulative.query_map(params![mode, cycle, value, value, mode, cycle], |row| {
                Ok(Point {
                    aid: row.get(0)?,
                    date: row.get(1)?,
                    value: row.get(2)?,
                    raids: row.get(3)?,
                    freshness: row.get(4)?,
                    confidence: 1.0,
                })
            })?,
        )?;
        for (kind, score_index) in [("tempo", 0), ("form", 1)] {
            aggregates += stage_aggregates(
                &mut aggregate_stage,
                scope,
                kind,
                latest.iter().zip(&updates).map(|(row, &(tempo, form))| {
                    Ok(Point {
                        date: row.point.date.clone(),
                        value: [tempo, form][score_index],
                        ..row.point
                    })
                }),
            )?;
        }
        for row in query.query_map(args, Interval::read)? {
            let row = row?;
            let (tempo, form, n) = if let Some(metrics) = row.metrics {
                let (tempo, form) = scorer.score(&metrics)?;
                (Some(tempo), Some(form), Some(latest.len() as i64))
            } else {
                (None, None, None)
            };
            intervals += score_stage.execute(params![row.id, tempo, form, n])?;
        }
    }
    Ok(Refresh {
        intervals,
        aggregates,
        generation,
    })
}

fn current_generation(db: &Connection, scope: Scope<'_>) -> Result<Option<i64>> {
    db.query_row(
        "SELECT generation FROM progression_materializations WHERE mode = ? AND cycle_id = ?",
        params![scope.mode, scope.cycle],
        |row| row.get(0),
    )
    .optional()
}

pub(crate) enum AggregatePublication {
    Published(i64),
    Superseded(i64),
}

impl AggregatePublication {
    fn generation(self) -> i64 {
        match self {
            Self::Published(generation) | Self::Superseded(generation) => generation,
        }
    }
}

fn publish(
    db: &Connection,
    scope: Scope<'_>,
    observed: i64,
    now: i64,
) -> Result<AggregatePublication> {
    let Scope {
        mode,
        cycle,
        bucket,
    } = scope;
    let next = db
        .query_row(
            "INSERT INTO progression_materializations
          (mode, cycle_id, generation, materialized_at, score_version) VALUES (?, ?, ?, ?, ?)
          ON CONFLICT(mode, cycle_id) DO UPDATE SET generation = excluded.generation,
            materialized_at = excluded.materialized_at, score_version = excluded.score_version
          WHERE progression_materializations.generation = ? RETURNING generation",
            params![mode, cycle, observed + 1, now, SCORE_VERSION, observed],
            |row| row.get(0),
        )
        .optional()?;
    let Some(generation) = next else {
        return current_generation(db, scope)?
            .map(AggregatePublication::Superseded)
            .ok_or(Error::QueryReturnedNoRows);
    };
    if bucket != Some(0.0) {
        let (condition, args): (&str, &[&dyn ToSql]) = if let Some(ref value) = bucket {
            (
                SNAPSHOT_BUCKET_SCOPE,
                &[&mode, &cycle, &mode, &cycle, value],
            )
        } else {
            ("", &[&mode, &cycle])
        };
        db.execute(&format!(
            "UPDATE progression_intervals AS i SET tempo_score = NULL, form_score = NULL, score_sample_n = NULL
             WHERE mode = ? AND cycle_id = ? {condition} AND id NOT IN (SELECT id FROM progression_score_stage)
               AND (tempo_score IS NOT NULL OR form_score IS NOT NULL OR score_sample_n IS NOT NULL)
               AND {UNCHANGED_INTERVAL}"
        ), args)?;
        db.execute(&format!(
            "UPDATE progression_intervals AS i SET tempo_score = s.tempo, form_score = s.form,
               score_sample_n = s.sample_n, score_version = ? FROM progression_score_stage s
             WHERE i.id = s.id AND (i.tempo_score IS NOT s.tempo OR i.form_score IS NOT s.form
               OR i.score_sample_n IS NOT s.sample_n OR i.score_version IS NOT ?) AND {UNCHANGED_INTERVAL}"
        ), params![SCORE_VERSION, SCORE_VERSION])?;
    }
    let min = bucket.map(|value| value - 10.0);
    let (condition, args): (&str, &[&dyn ToSql]) = if let Some(ref value) = min {
        ("AND bucket_min = ?", &[&mode, &cycle, value])
    } else {
        ("", &[&mode, &cycle])
    };
    db.execute(&format!("DELETE FROM daily_aggregates AS d WHERE mode = ? AND cycle_id = ? {condition}
        AND NOT EXISTS (SELECT 1 FROM progression_aggregate_stage s WHERE
          s.mode = d.mode AND s.cycle_id = d.cycle_id AND s.local_date = d.local_date AND s.kind = d.kind
          AND s.dimension = d.dimension AND s.bucket_min = d.bucket_min)"), args)?;
    db.execute_batch("INSERT INTO daily_aggregates SELECT * FROM progression_aggregate_stage WHERE true
      ON CONFLICT (mode, cycle_id, local_date, kind, dimension, bucket_min) DO UPDATE SET
        bucket_max = excluded.bucket_max, mean = excluded.mean, p25 = excluded.p25, p75 = excluded.p75, n = excluded.n,
        confidence = excluded.confidence, freshness_at = excluded.freshness_at, score_version = excluded.score_version
      WHERE (daily_aggregates.bucket_max, daily_aggregates.mean, daily_aggregates.p25, daily_aggregates.p75, daily_aggregates.n,
        daily_aggregates.confidence, daily_aggregates.freshness_at, daily_aggregates.score_version)
        IS NOT (excluded.bucket_max, excluded.mean, excluded.p25, excluded.p75, excluded.n, excluded.confidence,
        excluded.freshness_at, excluded.score_version)")?;
    Ok(AggregatePublication::Published(generation))
}

/// The PvE first-run bootstrap publishes the new baselines, their normalization
/// and the refreshed aggregates together in the caller's write transaction.
pub(crate) fn refresh_pve_bootstrap(db: &Connection, now: i64) -> Result<()> {
    let scope = Scope {
        mode: "pve",
        cycle: "persistent",
        bucket: None,
    };
    let staged = stage(db, scope, false)?;
    publish(db, scope, staged.generation, now)?;
    Ok(())
}

fn refresh(path: &Path, scope: Scope<'_>) -> Result<(Refresh, AggregatePublication)> {
    refresh_checked(path, scope, false, |_| Ok(()))
}

fn refresh_checked<E: From<Error>>(
    path: &Path,
    scope: Scope<'_>,
    active: bool,
    check: impl Fn(&Connection) -> std::result::Result<(), E>,
) -> std::result::Result<(Refresh, AggregatePublication), E> {
    // The scheduled Node job has already initialized the schema. Do not create
    // a database or run migrations on this connection.
    let mut db = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    db.busy_timeout(Duration::from_millis(250))?;
    db.execute_batch("PRAGMA foreign_keys = ON; PRAGMA temp_store = FILE")?;
    let read = db.transaction()?;
    check(&read)?;
    let staged = stage(&read, scope, active)?;
    read.commit()?;
    // A fresh transaction takes the writer only for reconciliation. The
    // staged revision checks protect rows changed since the read snapshot.
    let write = db.transaction()?;
    check(&write)?;
    let publication = publish(&write, scope, staged.generation, crate::now_ms())?;
    write.commit()?;
    Ok((staged, publication))
}

pub(crate) fn refresh_checked_season<E: From<Error>>(
    path: &Path,
    cycle: &str,
    check: impl Fn(&Connection) -> std::result::Result<(), E>,
) -> std::result::Result<AggregatePublication, E> {
    refresh_checked(
        path,
        Scope {
            mode: "seasonal",
            cycle,
            bucket: None,
        },
        true,
        check,
    )
    .map(|(_, publication)| publication)
}

pub(crate) fn refresh_scope(path: &Path, mode: &str, cycle: &str) -> Result<AggregatePublication> {
    refresh(
        path,
        Scope {
            mode,
            cycle,
            bucket: None,
        },
    )
    .map(|(_, publication)| publication)
}
pub fn run_cli() -> i32 {
    let result = (|| -> std::result::Result<_, Box<dyn std::error::Error>> {
        let mut args = env::args_os().skip(2);
        let path = args.next().ok_or("missing progression database path")?;
        let mode = args
            .next()
            .and_then(|value| value.into_string().ok())
            .ok_or("missing progression mode")?;
        let cycle = args
            .next()
            .and_then(|value| value.into_string().ok())
            .ok_or("missing progression cycle")?;
        let bucket = args
            .next()
            .map(|value| value.to_string_lossy().parse::<f64>())
            .transpose()?;
        if !matches!(mode.as_str(), "regular" | "pve" | "seasonal")
            || cycle.is_empty()
            || bucket.is_some_and(|value| !value.is_finite())
            || args.next().is_some()
        {
            return Err("expected PATH MODE CYCLE [BUCKET]".into());
        }
        Ok(refresh(
            Path::new(&path),
            Scope {
                mode: &mode,
                cycle: &cycle,
                bucket,
            },
        )?)
    })();
    match result {
        Ok((summary, publication)) => {
            println!(
                "{}",
                serde_json::json!({
                    "intervals": summary.intervals, "aggregates": summary.aggregates, "generation": publication.generation()
                })
            );
            0
        }
        Err(error) => {
            eprintln!("Progression aggregate refresh failed: {error}");
            if error.downcast_ref::<Error>().is_some_and(|error| {
                matches!(
                    error.sqlite_error_code(),
                    Some(ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked)
                )
            }) {
                75
            } else {
                1
            }
        }
    }
}
