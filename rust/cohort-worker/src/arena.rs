mod risk;

use super::{Bounds, MAX_VECTOR_BYTES, TARGET, VectorBudget, Window, select_window};
use rusqlite::{Connection, types::Value as SqlValue};
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;

const MODES: [&str; 6] = [
    "overall",
    "teamFight",
    "lastHero",
    "checkpoint",
    "blastGang",
    "shootOutDuo",
];
const METRICS: [&str; 5] = [
    "kd_ratio",
    "win_rate",
    "headshot_rate",
    "kills_per_match",
    "damage_per_match",
];
// Kept in parity tests against lib/arena/storage.ts.
const PARSER_VERSION: i64 = 5;
// A single bounded population cache; never keep one allocation per account or mode.
const MAX_OVERALL_CACHE_BYTES: usize = 16 * 1024 * 1024;
const COLUMNS: &str =
    "hours, games_count, kd_ratio, win_rate, headshot_rate, kills_per_match, damage_per_match";
// SQLite can probe the exclusion table by rowid directly. IS NOT TRUE
// preserves NOT EXISTS semantics even for legacy rows with NULL aid.
const BASE_WHERE: &str =
    "arena_mode = ? AND (arena_mode_stats.aid IN (SELECT aid FROM excluded_players)) IS NOT TRUE";

pub(super) struct CohortInput {
    aid: i64,
    mode: String,
    median: bool,
}

pub(super) struct AverageInput {
    mode: String,
    median: bool,
    dimension: String,
    metric: String,
    ranges: [Option<f64>; 4],
}

fn mode(value: Option<&Value>) -> Result<String, String> {
    value
        .and_then(Value::as_str)
        .filter(|mode| MODES.contains(mode))
        .map(str::to_string)
        .ok_or_else(|| "Invalid Arena mode".into())
}

fn optional_string<'a>(value: Option<&'a Value>, default: &'a str) -> Result<&'a str, String> {
    match value {
        None | Some(Value::Null) => Ok(default),
        Some(value) => value.as_str().ok_or_else(|| "Invalid Arena option".into()),
    }
}

fn median(value: Option<&Value>) -> Result<bool, String> {
    match optional_string(value, "trimmed_mean")? {
        "median" => Ok(true),
        "trimmed_mean" => Ok(false),
        _ => Err("Invalid Arena statistic".into()),
    }
}

pub(super) fn parse_cohort(args: &[Value]) -> Result<CohortInput, String> {
    if !(2..=3).contains(&args.len()) {
        return Err("Invalid Arena cohort arguments".into());
    }
    let aid = args[0]
        .as_i64()
        .filter(|aid| *aid > 0 && *aid <= 9_007_199_254_740_991)
        .ok_or("Invalid Arena account ID")?;
    Ok(CohortInput {
        aid,
        mode: mode(args.get(1))?,
        median: median(args.get(2))?,
    })
}

pub(super) fn parse_average(args: &[Value]) -> Result<AverageInput, String> {
    if args.len() != 1 || !args[0].is_object() {
        return Err("Invalid Arena population arguments".into());
    }
    let value = &args[0];
    let dimension = optional_string(value.get("dimension"), "matches")?;
    if !["hours", "matches"].contains(&dimension) {
        return Err("Invalid Arena dimension".into());
    }
    let metric = optional_string(value.get("metric"), "players")?;
    if metric != "players" && !METRICS.contains(&metric) {
        return Err("Invalid Arena metric".into());
    }
    let mut ranges = [None; 4];
    for (index, key) in ["minHours", "maxHours", "minMatches", "maxMatches"]
        .iter()
        .enumerate()
    {
        if let Some(value) = value.get(key).filter(|value| !value.is_null()) {
            ranges[index] = Some(
                value
                    .as_f64()
                    .filter(|n| n.is_finite() && *n >= 0.0)
                    .ok_or("Invalid Arena range")?,
            );
        }
    }
    for pair in [0, 2] {
        if let (Some(min), Some(max)) = (ranges[pair], ranges[pair + 1])
            && min > max
        {
            return Err("Invalid Arena range".into());
        }
    }
    Ok(AverageInput {
        mode: mode(value.get("mode"))?,
        median: median(value.get("statistic"))?,
        dimension: dimension.into(),
        metric: metric.into(),
        ranges,
    })
}

pub(super) fn ready(db: &Connection) -> bool {
    db.prepare(&format!("SELECT {COLUMNS},parser_version,aid,arena_mode FROM arena_mode_stats WHERE NOT EXISTS (SELECT 1 FROM excluded_players WHERE aid=arena_mode_stats.aid) LIMIT 0")).is_ok()
}

// Node's Arena reader accepts only finite numeric SQLite values. Text/blob
// legacy values are missing evidence, not a failure of the complete cohort.
fn number(row: &rusqlite::Row<'_>, index: usize) -> rusqlite::Result<Option<f64>> {
    use rusqlite::types::ValueRef;
    Ok(match row.get_ref(index)? {
        ValueRef::Integer(value) => Some(value as f64),
        ValueRef::Real(value) if value.is_finite() => Some(value),
        _ => None,
    })
}
fn statistic(values: &mut [f64], median: bool) -> Option<f64> {
    if values.is_empty() {
        return None;
    }
    let n = values.len();
    let result = if median {
        match super::middle_values(values) {
            [one] => *one,
            [low, high] => (low + high) / 2.0,
            _ => unreachable!(),
        }
    } else {
        values.sort_unstable_by(f64::total_cmp);
        let trim = if n >= TARGET {
            (n as f64 * 0.05).floor() as usize
        } else {
            0
        };
        values[trim..n - trim].iter().sum::<f64>() / (n - 2 * trim) as f64
    };
    result.is_finite().then_some(result)
}

fn summary(values: &mut [f64], median: bool, minimum: usize) -> Value {
    let n = values.len();
    json!({ "value": if n >= minimum { statistic(values, median) } else { None }, "count": n,
        "reason": if n == 0 { Some("no_valid_values") } else if n < minimum { Some("insufficient_values") } else { None } })
}

struct Samples {
    n: usize,
    values: [Vec<f64>; 6],
    hours: Option<Bounds>,
    matches: Option<Bounds>,
}
impl Samples {
    fn new() -> Self {
        Self {
            n: 0,
            values: std::array::from_fn(|_| Vec::new()),
            hours: None,
            matches: None,
        }
    }
    fn add(&mut self, row: &[Option<f64>; 7], budget: &mut VectorBudget) -> Result<(), String> {
        self.n += 1;
        for (range, value) in [(&mut self.hours, row[0]), (&mut self.matches, row[1])] {
            if let Some(value) = value {
                super::Population::include_range(range, value);
            }
        }
        for index in 0..6 {
            if let Some(value) = row[if index == 5 { 1 } else { index + 2 }] {
                budget.push_item(&mut self.values[index], value)?;
            }
        }
        Ok(())
    }
    fn metrics(&mut self, median: bool, minimum: usize) -> Value {
        Value::Object(
            METRICS
                .iter()
                .enumerate()
                .map(|(index, metric)| {
                    (
                        (*metric).into(),
                        summary(&mut self.values[index], median, minimum),
                    )
                })
                .collect(),
        )
    }
}

fn nullable_bounds(bounds: Option<Bounds>) -> Value {
    bounds
        .map(Bounds::json)
        .unwrap_or_else(|| json!({"min":null,"max":null}))
}
fn proportional(center: f64, percent: u32) -> Bounds {
    let ratio = f64::from(percent) / 100.0;
    Bounds {
        min: (center * (1.0 - ratio)).max(0.0),
        max: center * (1.0 + ratio),
    }
}
fn statistic_name(median: bool) -> &'static str {
    if median { "median" } else { "trimmed_mean" }
}

fn condition(
    mode: &str,
    except_aid: Option<i64>,
    ranges: [Option<f64>; 4],
) -> (String, Vec<SqlValue>) {
    let mut sql = format!("{BASE_WHERE} AND games_count >= 10 AND parser_version = ?");
    let mut params = vec![
        SqlValue::Text(mode.into()),
        SqlValue::Integer(PARSER_VERSION),
    ];
    if let Some(aid) = except_aid {
        sql.push_str(" AND aid != ?");
        params.push(SqlValue::Integer(aid));
    }
    for (range, clause) in ranges.into_iter().zip([
        "hours >= ?",
        "hours <= ?",
        "games_count >= ?",
        "games_count <= ?",
    ]) {
        if let Some(value) = range {
            sql.push_str(" AND ");
            sql.push_str(clause);
            params.push(SqlValue::Real(value));
        }
    }
    (sql, params)
}

fn scan(
    db: &Connection,
    mode: &str,
    aid: Option<i64>,
    ranges: [Option<f64>; 4],
    mut visit: impl FnMut([Option<f64>; 7]) -> Result<(), String>,
) -> Result<(), String> {
    let (condition, params) = condition(mode, aid, ranges);
    let mut statement = db
        .prepare_cached(&format!(
            "SELECT {COLUMNS} FROM arena_mode_stats WHERE {condition}"
        ))
        .map_err(|e| e.to_string())?;
    let mut rows = statement
        .query(rusqlite::params_from_iter(params))
        .map_err(|e| e.to_string())?;
    while let Some(row) = rows.next().map_err(|e| e.to_string())? {
        let mut values = [None; 7];
        for (index, value) in values.iter_mut().enumerate() {
            *value = number(row, index).map_err(|e| e.to_string())?;
        }
        visit(values)?;
    }
    Ok(())
}

fn empty_cohort(input: &CohortInput) -> Value {
    let mut samples = Samples::new();
    json!({"aid":input.aid,"mode":input.mode,"statistic":statistic_name(input.median),"target":{"hours":null,"matches":null},
        "percent":30,"sampleN":0,"required":20,"quality":"unavailable","reason":"target_unavailable",
        "metrics":samples.metrics(input.median,20),"averageMatches":summary(&mut [],input.median,20),
        "strategy":if input.mode=="overall" {"population"} else {"matched"},
        "bounds":{"hours":{"min":null,"max":null},"matches":{"min":if input.mode=="overall" {Some(10)} else {None},"max":null}}})
}

/// A prepared Overall population for the identical SQLite snapshot. It retains
/// account identity only to reproduce the SQL leave-one-out query exactly,
/// including duplicate legacy accounts, NULL metrics and sparse samples.
struct PreparedOverall {
    aids: Vec<i64>,
    values: [Vec<(f64, i64)>; 6],
}

impl PreparedOverall {
    fn read(db: &Connection, limit: usize) -> Result<Self, String> {
        let (condition, params) = condition("overall", None, [None; 4]);
        let mut statement = db
            .prepare_cached(&format!(
                "SELECT aid,{COLUMNS} FROM arena_mode_stats WHERE {condition} AND aid IS NOT NULL"
            ))
            .map_err(|e| e.to_string())?;
        let mut rows = statement
            .query(rusqlite::params_from_iter(params))
            .map_err(|e| e.to_string())?;
        let mut this = Self {
            aids: Vec::new(),
            values: std::array::from_fn(|_| Vec::new()),
        };
        let mut budget = VectorBudget { used: 0, limit };
        while let Some(row) = rows.next().map_err(|e| e.to_string())? {
            // Non-integral legacy IDs fall back to SQLite's existing comparison,
            // rather than coercing them differently from WHERE aid != ?.
            let aid = row.get::<_, i64>(0).map_err(|e| e.to_string())?;
            budget.push_item(&mut this.aids, aid)?;
            for index in 0..6 {
                if let Some(value) = number(row, if index == 5 { 2 } else { index + 3 })
                    .map_err(|e| e.to_string())?
                {
                    budget.push_item(&mut this.values[index], (value, aid))?;
                }
            }
        }
        this.aids.sort_unstable();
        for values in &mut this.values {
            values.sort_unstable_by(|a, b| a.0.total_cmp(&b.0));
        }
        Ok(this)
    }

    fn result(&self, aid: i64, median: bool) -> (usize, Value, Value) {
        let excluded = self.aids.partition_point(|value| *value <= aid)
            - self.aids.partition_point(|value| *value < aid);
        let metrics = Value::Object(
            METRICS
                .iter()
                .enumerate()
                .map(|(index, name)| {
                    (
                        (*name).into(),
                        Self::summary(&self.values[index], aid, median),
                    )
                })
                .collect(),
        );
        (
            self.aids.len() - excluded,
            metrics,
            Self::summary(&self.values[5], aid, median),
        )
    }

    fn summary(sorted: &[(f64, i64)], aid: i64, median: bool) -> Value {
        let n = sorted.iter().filter(|(_, owner)| *owner != aid).count();
        let value = if n < TARGET {
            None
        } else {
            // Filtering a sorted vector is equivalent to sorting the filtered
            // values. Sum in the original sorted order (no prefix subtraction).
            let (offset, count) = if median {
                ((n - 1) / 2, 2 - n % 2)
            } else {
                let trim = (n as f64 * 0.05).floor() as usize;
                (trim, n - 2 * trim)
            };
            let mut selected = sorted
                .iter()
                .filter(|(_, owner)| *owner != aid)
                .skip(offset)
                .take(count)
                .map(|(value, _)| *value);
            let result = if median {
                let first = selected.next().expect("nonempty median");
                if count == 1 {
                    first
                } else {
                    (first + selected.next().expect("second median")) / 2.0
                }
            } else {
                selected.sum::<f64>() / count as f64
            };
            result.is_finite().then_some(result)
        };
        json!({"value":value,"count":n,"reason":if n==0 {Some("no_valid_values")} else if n<TARGET {Some("insufficient_values")}else{None}})
    }
}

// The legacy scan already knows the size of each filtered vector. Estimate
// geometric capacities before attempting a second scan, including room for
// the excluded target. An oversized population falls back without rebuilding
// on every unrelated SQLite commit.
fn estimate_overall_bytes(rows: usize, counts: [usize; 6]) -> usize {
    let bytes = |count: usize, item: usize| {
        count
            .saturating_add(1)
            .max(4)
            .checked_next_power_of_two()
            .unwrap_or(usize::MAX)
            .saturating_mul(item)
    };
    counts
        .into_iter()
        .fold(bytes(rows, size_of::<i64>()), |sum, count| {
            sum.saturating_add(bytes(count, size_of::<(f64, i64)>()))
        })
}

#[derive(Default)]
pub(super) struct OverallCache {
    stamp: Option<(i64, u64)>,
    stable_reads: usize,
    attempted: bool,
    estimated_bytes: Option<usize>,
    rejected_estimate: Option<usize>,
    prepared: Option<PreparedOverall>,
}

impl OverallCache {
    fn observe_legacy(&mut self, samples: &Samples) {
        self.estimated_bytes = Some(estimate_overall_bytes(
            samples.n,
            std::array::from_fn(|i| samples.values[i].len()),
        ));
    }

    fn should_prepare(&self, median: bool) -> bool {
        // Sorting is already needed by a trimmed mean; a median-only stream
        // needs more evidence of stability to justify sorting the whole cache.
        let min_reads = if median { 4 } else { 3 };
        !self.attempted && self.stable_reads >= min_reads
            && self.estimated_bytes.is_some_and(|estimate| {
                estimate <= MAX_OVERALL_CACHE_BYTES
                    // A legacy duplicate or allocator may exceed our estimate.
                    // Retry a failed preparation only after meaningful shrinkage
                    // (or a new connection), not after a mere unrelated commit.
                    && self.rejected_estimate.is_none_or(|rejected| estimate.saturating_add(1024 * 1024) <= rejected)
            })
    }

    fn result(
        &mut self,
        snapshot: &Connection,
        aid: i64,
        median: bool,
    ) -> Option<(usize, Value, Value)> {
        let version: i64 = match snapshot.pragma_query_value(None, "data_version", |row| row.get(0))
        {
            Ok(version) => version,
            Err(_) => {
                *self = Self::default();
                return None;
            }
        };
        // Called only after the target SELECT has pinned the transaction's
        // WAL snapshot. data_version tracks commits on other connections;
        // total_changes also protects local writers in tests/legacy callers.
        let stamp = (version, snapshot.total_changes());
        if self.stamp != Some(stamp) {
            self.stamp = Some(stamp);
            self.prepared = None;
            self.stable_reads = 1;
            self.attempted = false;
            self.estimated_bytes = None;
            // Under unrelated write churn, use the existing cold path rather
            // than rebuilding a population on every new snapshot.
            return None;
        }
        self.stable_reads = self.stable_reads.saturating_add(1);
        if self.should_prepare(median) {
            self.attempted = true;
            match PreparedOverall::read(snapshot, MAX_OVERALL_CACHE_BYTES) {
                Ok(data) => {
                    self.prepared = Some(data);
                    self.rejected_estimate = None;
                }
                Err(_) => self.rejected_estimate = self.estimated_bytes,
            }
        }
        self.prepared.as_ref().map(|data| data.result(aid, median))
    }
}

#[cfg(test)]
pub(super) fn cohort(db: &mut Connection, input: &CohortInput) -> Result<Value, String> {
    cohort_impl(db, input, None)
}

pub(super) fn cohort_cached(
    db: &mut Connection,
    input: &CohortInput,
    cache: &mut OverallCache,
) -> Result<Value, String> {
    cohort_impl(db, input, Some(cache))
}

fn cohort_impl(
    db: &mut Connection,
    input: &CohortInput,
    mut cache: Option<&mut OverallCache>,
) -> Result<Value, String> {
    let tx = db.transaction().map_err(|e| e.to_string())?;
    let mut statement = tx.prepare_cached(&format!("SELECT hours,games_count,parser_version FROM arena_mode_stats WHERE {BASE_WHERE} AND aid=? LIMIT 1")).map_err(|e| e.to_string())?;
    let target = statement
        .query_row(rusqlite::params![input.mode, input.aid], |row| {
            Ok((number(row, 0)?, number(row, 1)?, number(row, 2)?))
        })
        .optional()
        .map_err(|e| e.to_string())?;
    drop(statement);
    let Some((hours, matches, parser)) = target else {
        return Ok(empty_cohort(input));
    };
    if parser != Some(PARSER_VERSION as f64)
        || matches.is_none_or(|n| n < 1.0)
        || (input.mode != "overall" && hours.is_none())
    {
        return Ok(empty_cohort(input));
    }
    let matches = matches.unwrap();
    let mut percent = 30;
    let mut ranges = [None; 4];
    let mut bounds = json!({"hours":{"min":null,"max":null},"matches":{"min":10,"max":null}});
    if input.mode != "overall" {
        let h = hours.unwrap();
        let (eligible, params) = condition(&input.mode, Some(input.aid), [None; 4]);
        let query = format!(
            "SELECT 1 FROM arena_mode_stats WHERE {eligible} AND hours BETWEEN ? AND ? AND games_count BETWEEN ? AND ?"
        );
        let window = select_window(&tx, &query, params, |params, percent| {
            let hr = proportional(h, percent);
            let mr = proportional(matches, percent);
            params.extend([hr.min, hr.max, mr.min, mr.max].map(SqlValue::Real));
        })?;
        if let Window::Matched(value) = window {
            percent = value;
        }
        let hr = proportional(h, percent);
        let mr = proportional(matches, percent);
        bounds = json!({"hours":hr.json(),"matches":mr.json()});
        if let Window::Insufficient(count) = window {
            let mut answer = empty_cohort(input);
            answer["target"] = json!({"hours":hours,"matches":matches});
            answer["bounds"] = bounds;
            answer["sampleN"] = json!(count);
            answer["reason"] = json!("insufficient_cohort");
            return Ok(answer);
        }
        ranges = [Some(hr.min), Some(hr.max), Some(mr.min), Some(mr.max)];
    }
    let prepared = if input.mode == "overall" {
        cache
            .as_deref_mut()
            .and_then(|cache| cache.result(&tx, input.aid, input.median))
    } else {
        None
    };
    let (sample_n, metrics, average_matches) = if let Some(result) = prepared {
        result
    } else {
        let mut samples = Samples::new();
        let mut budget = VectorBudget {
            used: 0,
            limit: MAX_VECTOR_BYTES,
        };
        scan(&tx, &input.mode, Some(input.aid), ranges, |row| {
            samples.add(&row, &mut budget)
        })?;
        if input.mode == "overall"
            && let Some(cache) = cache
        {
            cache.observe_legacy(&samples);
        }
        (
            samples.n,
            samples.metrics(input.median, TARGET),
            summary(&mut samples.values[5], input.median, TARGET),
        )
    };
    let sufficient = sample_n >= TARGET;
    let answer = json!({"aid":input.aid,"mode":input.mode,"strategy":if input.mode=="overall"{"population"}else{"matched"},
        "statistic":statistic_name(input.median),"target":{"hours":hours,"matches":matches},"percent":percent,"bounds":bounds,
        "sampleN":sample_n,"required":20,"quality":if sufficient{"sufficient"}else{"unavailable"},"reason":if sufficient{None}else{Some("insufficient_cohort")},
        "metrics":metrics,"averageMatches":average_matches});
    tx.commit().map_err(|e| e.to_string())?;
    Ok(answer)
}

fn bucket(value: f64, hours: bool) -> (f64, Option<f64>) {
    let (split, cap, small, large) = if hours {
        (2000.0, 10000.0, 50.0, 100.0)
    } else {
        (1000.0, 3000.0, 25.0, 50.0)
    };
    if value >= cap {
        return (cap, None);
    }
    let min = if value < split {
        (value / small).floor() * small
    } else {
        split + ((value - split) / large).floor() * large
    };
    (min, Some(min + if value < split { small } else { large }))
}

fn population(db: &Connection) -> Result<Value, String> {
    // The production primary key guarantees one row per account in each
    // group. Keep DISTINCT for older imports without that guarantee.
    let unique = db
        .query_row(
            "SELECT count(*)=2 AND count(*) FILTER (WHERE name IN ('aid','arena_mode'))=2
         FROM pragma_table_info('arena_mode_stats') WHERE pk>0",
            [],
            |row| row.get::<_, bool>(0),
        )
        .unwrap_or(false);
    let counter = if unique {
        "COUNT(aid)"
    } else {
        "COUNT(DISTINCT aid)"
    };
    let mut statement = db.prepare_cached(&format!(
        "SELECT arena_mode,
            {counter} FILTER (WHERE arena_mode='overall'),
            {counter} FILTER (WHERE arena_mode<>'overall' AND typeof(games_count)='integer' AND games_count>=1)
         FROM arena_mode_stats WHERE parser_version=? AND NOT EXISTS
            (SELECT 1 FROM excluded_players tombstone WHERE tombstone.aid=arena_mode_stats.aid)
         GROUP BY arena_mode"
    )).map_err(|e|e.to_string())?;
    let mut rows = statement
        .query([PARSER_VERSION])
        .map_err(|e| e.to_string())?;
    let mut played: Map<String, Value> = MODES[1..]
        .iter()
        .map(|mode| ((*mode).into(), json!(0)))
        .collect();
    let mut scanned = 0_i64;
    while let Some(row) = rows.next().map_err(|e| e.to_string())? {
        let mode: String = row.get(0).map_err(|e| e.to_string())?;
        if mode == "overall" {
            scanned = row.get(1).map_err(|e| e.to_string())?;
        } else if played.contains_key(&mode) {
            played.insert(
                mode,
                json!(row.get::<_, i64>(2).map_err(|e| e.to_string())?),
            );
        }
    }
    Ok(json!({"scannedAccounts":scanned,"playedAccounts":played}))
}

pub(super) fn average(db: &mut Connection, input: &AverageInput) -> Result<Value, String> {
    let tx = db.transaction().map_err(|e| e.to_string())?;
    let counts = population(&tx)?;
    let [result] = averages(&tx, input, &counts, [input.median])?;
    tx.commit().map_err(|e| e.to_string())?;
    Ok(result)
}

// Pin one snapshot across all five modes, but release per-mode samples
// before reading the next mode. "overall" contributes to coverage only.
pub(super) fn publication(db: &mut Connection) -> Result<Value, String> {
    let tx = db.transaction().map_err(|e| e.to_string())?;
    let counts = population(&tx)?;
    let mut variants = Map::new();
    for mode in &MODES[1..] {
        let input = parse_average(&[json!({"mode":mode})])?;
        let medians = [false, true];
        let results = averages(&tx, &input, &counts, medians)?;
        for (median, result) in medians.into_iter().zip(results) {
            let statistic = statistic_name(median);
            variants.insert(format!("standard:{mode}:{statistic}"), result);
        }
    }
    tx.commit().map_err(|e| e.to_string())?;
    Ok(Value::Object(variants))
}

fn averages<const N: usize>(
    db: &Connection,
    input: &AverageInput,
    counts: &Value,
    medians: [bool; N],
) -> Result<[Value; N], String> {
    let mut samples = Samples::new();
    let mut budget = VectorBudget {
        used: 0,
        limit: MAX_VECTOR_BYTES,
    };
    let mut buckets: BTreeMap<String, (f64, Option<f64>, Samples)> = BTreeMap::new();
    scan(db, &input.mode, None, input.ranges, |row| {
        samples.add(&row, &mut budget)?;
        if let Some(value) = row[if input.dimension == "hours" { 0 } else { 1 }] {
            let (min, max) = bucket(value, input.dimension == "hours");
            let group = buckets
                .entry(min.to_string())
                .or_insert_with(|| (min, max, Samples::new()));
            group.2.add(&row, &mut budget)?;
        }
        Ok(())
    })?;
    let coverage: Map<String, Value> = METRICS
        .iter()
        .enumerate()
        .map(|(index, metric)| {
            (
                (*metric).into(),
                json!(if samples.n == 0 {
                    0.0
                } else {
                    samples.values[index].len() as f64 / samples.n as f64
                }),
            )
        })
        .collect();
    let mut buckets: Vec<_> = buckets.into_values().collect();
    buckets.sort_unstable_by(|a, b| a.0.total_cmp(&b.0));
    Ok(medians.map(|median| {
        let groups: Vec<_> = buckets.iter_mut().map(|(min, max, samples)| {
            json!({"min":min, "max":max, "sampleN":samples.n, "metrics":samples.metrics(median, 0)})
        }).collect();
        json!({
            "filterIdentity": {"mode": input.mode, "statistic": statistic_name(median),
                "dimension": input.dimension, "metric": input.metric,
                "minHours": input.ranges[0], "maxHours": input.ranges[1],
                "minMatches": input.ranges[2], "maxMatches": input.ranges[3]},
            "sampleN": samples.n, "total": samples.n, "coverage": coverage,
            "bounds": {"hours": nullable_bounds(samples.hours), "matches": nullable_bounds(samples.matches)},
            "metrics": samples.metrics(median, 0),
            "averageMatches": summary(&mut samples.values[5], median, 0),
            "buckets": groups, "population": counts
        })
    }))
}

use rusqlite::OptionalExtension;

pub(super) fn risk(db: &mut Connection, args: &[Value]) -> Result<Value, String> {
    risk::run(db, args)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn sparse_summary_and_naive_arithmetic_match_arena() {
        assert_eq!(summary(&mut [], false, 20)["reason"], "no_valid_values");
        assert_eq!(
            summary(&mut [0.0, 2.0], true, 20)["reason"],
            "insufficient_values"
        );
        assert_eq!(summary(&mut [0.0, 2.0], true, 0)["value"], 1.0);
        assert_eq!(statistic(&mut [1.0, 2.0, 8.0, 90.0], true), Some(5.0));
    }
    #[test]
    fn bucket_edges_and_proportional_ranges_keep_arena_conventions() {
        assert_eq!(bucket(1999.0, true), (1950.0, Some(2000.0)));
        assert_eq!(bucket(2000.0, true), (2000.0, Some(2100.0)));
        assert_eq!(bucket(3000.0, false), (3000.0, None));
        assert_eq!(proportional(1.1, 10).min, 1.1 * 0.9);
    }
    #[test]
    fn validation_rejects_modes_statistics_and_reversed_ranges() {
        assert!(parse_cohort(&[json!(1), json!("bad")]).is_err());
        assert!(parse_average(&[json!({"mode":"overall","minHours":20,"maxHours":10})]).is_err());
        assert!(
            parse_average(&[json!({"mode":"overall","metric":"kd_ratio","dimension":"hours"})])
                .is_ok()
        );
    }
    fn database() -> Connection {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch("CREATE TABLE arena_mode_stats(aid INTEGER,arena_mode TEXT,hours REAL,games_count INTEGER,kd_ratio REAL,win_rate REAL,headshot_rate REAL,kills_per_match REAL,damage_per_match REAL,parser_version INTEGER,PRIMARY KEY(aid,arena_mode));CREATE TABLE excluded_players(aid INTEGER PRIMARY KEY);").unwrap();
        db
    }

    #[test]
    fn scan_skips_exclusions_and_target_but_keeps_legacy_null_aid() {
        let db = database();
        db.execute_batch(
            "INSERT INTO excluded_players VALUES (2);
             INSERT INTO arena_mode_stats(aid,arena_mode,games_count,parser_version)
             VALUES (1,'overall',10,5),(2,'overall',11,5),(3,'overall',12,5),(NULL,'overall',13,5);",
        )
        .unwrap();
        let mut games = Vec::new();
        scan(&db, "overall", Some(1), [None; 4], |row| {
            games.push(row[1].unwrap() as i64);
            Ok(())
        })
        .unwrap();
        assert_eq!(games, [12]);
        games.clear();
        scan(&db, "overall", None, [None; 4], |row| {
            games.push(row[1].unwrap() as i64);
            Ok(())
        })
        .unwrap();
        games.sort_unstable();
        assert_eq!(games, [10, 12, 13]);
    }

    #[test]
    fn overall_preparation_matches_legacy_exclusions_duplicates_and_sparse_metrics() {
        let mut db = database();
        db.execute_batch(
            "WITH RECURSIVE ids(aid) AS (VALUES(1) UNION ALL SELECT aid+1 FROM ids WHERE aid<73)
             INSERT INTO arena_mode_stats(aid,arena_mode,hours,games_count,kd_ratio,win_rate,headshot_rate,kills_per_match,damage_per_match,parser_version)
             SELECT aid,'overall',CASE aid%7 WHEN 0 THEN NULL ELSE 100+aid END,
              CASE aid%11 WHEN 0 THEN 5 ELSE 100+aid END,
              CASE aid%5 WHEN 0 THEN NULL ELSE aid%17 END,
              CASE aid%19 WHEN 0 THEN 13 ELSE NULL END,
              CASE aid%3 WHEN 0 THEN 'bad' ELSE aid%21 END,
              aid%13-3,aid%17,CASE aid%23 WHEN 0 THEN 4 ELSE 5 END FROM ids;
             INSERT INTO excluded_players VALUES (3),(5);
             INSERT INTO arena_mode_stats(aid,arena_mode,games_count,kd_ratio,parser_version) VALUES(NULL,'overall',100,999,5);
             ALTER TABLE arena_mode_stats RENAME TO original;
             CREATE TABLE arena_mode_stats AS SELECT * FROM original UNION ALL SELECT * FROM original WHERE aid=2;",
        ).unwrap();
        let mut cache = OverallCache::default();
        for statistic in ["trimmed_mean", "median"] {
            for aid in [1, 2, 3, 5, 11, 23, 45, 70, 99] {
                let input =
                    parse_cohort(&[json!(aid), json!("overall"), json!(statistic)]).unwrap();
                let expected = cohort(&mut db, &input).unwrap();
                assert_eq!(
                    cohort_cached(&mut db, &input, &mut cache).unwrap(),
                    expected
                );
            }
        }
        assert!(cache.prepared.is_some());
        assert!(PreparedOverall::read(&db, 16).is_err());
        let input = parse_cohort(&[json!(1), json!("overall")]).unwrap();
        db.execute("INSERT INTO excluded_players VALUES (7)", [])
            .unwrap();
        let expected = cohort(&mut db, &input).unwrap();
        assert_eq!(
            cohort_cached(&mut db, &input, &mut cache).unwrap(),
            expected
        );
        assert!(cache.prepared.is_none());
        assert_eq!(
            cohort_cached(&mut db, &input, &mut cache).unwrap(),
            expected
        );
        assert!(cache.prepared.is_none());
        assert_eq!(
            cohort_cached(&mut db, &input, &mut cache).unwrap(),
            expected
        );
        assert!(cache.prepared.is_some());
    }

    #[test]
    fn overall_admission_rejects_oversize_and_recovers_when_population_shrinks() {
        let large = estimate_overall_bytes(140_000, [140_000; 6]);
        let small = estimate_overall_bytes(60_000, [60_000; 6]);
        assert!(large > MAX_OVERALL_CACHE_BYTES && small < MAX_OVERALL_CACHE_BYTES);
        let mut cache = OverallCache {
            stable_reads: 4,
            estimated_bytes: Some(large),
            ..Default::default()
        };
        assert!(!cache.should_prepare(false));
        cache.estimated_bytes = Some(small);
        cache.stable_reads = 2;
        assert!(!cache.should_prepare(false));
        cache.stable_reads = 3;
        assert!(!cache.should_prepare(true));
        assert!(cache.should_prepare(false));
        cache.stable_reads = 4;
        assert!(cache.should_prepare(true));
        cache.rejected_estimate = Some(small);
        assert!(!cache.should_prepare(true));
        cache.estimated_bytes = Some(estimate_overall_bytes(20_000, [20_000; 6]));
        assert!(cache.should_prepare(true));
    }

    #[test]
    fn overall_preparation_uses_pinned_wal_snapshot_and_invalidates_external_commit() {
        let dir = std::env::temp_dir().join(format!(
            "tarkov-arena-cache-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir(&dir).unwrap();
        let path = dir.join("players.db");
        {
            let writer = Connection::open(&path).unwrap();
            writer.execute_batch("PRAGMA journal_mode=WAL;
                CREATE TABLE arena_mode_stats(aid INTEGER,arena_mode TEXT,hours REAL,games_count INTEGER,kd_ratio REAL,win_rate REAL,headshot_rate REAL,kills_per_match REAL,damage_per_match REAL,parser_version INTEGER,PRIMARY KEY(aid,arena_mode));
                CREATE TABLE excluded_players(aid INTEGER PRIMARY KEY);
                WITH RECURSIVE ids(aid) AS (VALUES(1) UNION ALL SELECT aid+1 FROM ids WHERE aid<50)
                INSERT INTO arena_mode_stats(aid,arena_mode,hours,games_count,kd_ratio,parser_version)
                SELECT aid,'overall',100,100,2,5 FROM ids;").unwrap();
            let mut reader =
                Connection::open_with_flags(&path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
                    .unwrap();
            let input = parse_cohort(&[json!(1), json!("overall")]).unwrap();
            let mut cache = OverallCache::default();
            let first = cohort_cached(&mut reader, &input, &mut cache).unwrap();
            assert_eq!(
                cohort_cached(&mut reader, &input, &mut cache).unwrap(),
                first
            );
            assert!(cache.prepared.is_none());
            assert_eq!(
                cohort_cached(&mut reader, &input, &mut cache).unwrap(),
                first
            );
            assert!(cache.prepared.is_some());
            let tx = reader.transaction().unwrap();
            let value: f64 = tx
                .query_row(
                    "SELECT kd_ratio FROM arena_mode_stats WHERE aid=1",
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(value, 2.0);
            let stamp = cache.stamp;
            writer
                .execute("UPDATE arena_mode_stats SET kd_ratio=10", [])
                .unwrap();
            writer
                .execute("INSERT INTO excluded_players VALUES (2)", [])
                .unwrap();
            let (n, metrics, _) = cache.result(&tx, 1, false).unwrap();
            assert_eq!(cache.stamp, stamp);
            assert_eq!(n, 49);
            assert_eq!(metrics["kd_ratio"]["value"], 2.0);
            tx.commit().unwrap();
            let fresh = cohort(&mut reader, &input).unwrap();
            assert_eq!(fresh["sampleN"], 48);
            assert_eq!(fresh["metrics"]["kd_ratio"]["value"], 10.0);
            assert_eq!(
                cohort_cached(&mut reader, &input, &mut cache).unwrap(),
                fresh
            );
            assert!(cache.prepared.is_none());
            assert_eq!(
                cohort_cached(&mut reader, &input, &mut cache).unwrap(),
                fresh
            );
            assert!(cache.prepared.is_none());
            assert_eq!(
                cohort_cached(&mut reader, &input, &mut cache).unwrap(),
                fresh
            );
            assert!(cache.prepared.is_some());
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn coverage_counts_unique_and_legacy_rows_identically() {
        let db = database();
        db.execute_batch(
            "INSERT INTO arena_mode_stats(aid,arena_mode,games_count,parser_version) VALUES
             (1,'overall',0,5),(2,'overall',10,5),(NULL,'overall',10,5),
             (1,'lastHero',1,5),(2,'lastHero',3,5),(3,'lastHero',1.5,5),
             (4,'lastHero',0,5),(5,'lastHero',1,4);
             INSERT INTO excluded_players VALUES (2);",
        )
        .unwrap();
        let counts = population(&db).unwrap();
        assert_eq!(counts["scannedAccounts"], 1);
        assert_eq!(counts["playedAccounts"]["lastHero"], 1);
        db.execute_batch(
            "ALTER TABLE arena_mode_stats RENAME TO original;
             CREATE TABLE arena_mode_stats AS SELECT * FROM original UNION ALL SELECT * FROM original;"
        ).unwrap();
        assert_eq!(population(&db).unwrap(), counts);
    }

    #[test]
    fn overall_allows_unknown_hours_and_named_modes_never_use_population_fallback() {
        let mut db = database();
        db.execute_batch("INSERT INTO arena_mode_stats(aid,arena_mode,hours,games_count,parser_version)VALUES(1,'overall',NULL,1,5),(1,'lastHero',100,100,5);").unwrap();
        for aid in 2..=21 {
            db.execute("INSERT INTO arena_mode_stats(aid,arena_mode,hours,games_count,kd_ratio,parser_version)VALUES(?1,'overall',NULL,10,2,5)",[aid]).unwrap();
            db.execute("INSERT INTO arena_mode_stats(aid,arena_mode,hours,games_count,kd_ratio,parser_version)VALUES(?1,'lastHero',1000,100,2,5)",[aid]).unwrap();
        }
        let input = parse_cohort(&[json!(1), json!("overall")]).unwrap();
        let result = cohort(&mut db, &input).unwrap();
        assert_eq!(result["sampleN"], 20);
        assert_eq!(result["strategy"], "population");
        assert!(result["target"]["hours"].is_null());
        assert_eq!(result["metrics"]["kd_ratio"]["value"], 2.0);
        let input = parse_cohort(&[json!(1), json!("lastHero")]).unwrap();
        let result = cohort(&mut db, &input).unwrap();
        assert_eq!(result["sampleN"], 0);
        assert_eq!(result["strategy"], "matched");
        assert_eq!(result["reason"], "insufficient_cohort");
        assert_eq!(result["metrics"]["kd_ratio"]["count"], 0);
        db.execute_batch("INSERT INTO excluded_players VALUES(1)")
            .unwrap();
        assert_eq!(
            cohort(&mut db, &input).unwrap()["reason"],
            "target_unavailable"
        );
    }

    #[test]
    fn population_keeps_sparse_metrics_and_strict_played_account_counts() {
        let mut db = database();
        db.execute_batch("INSERT INTO arena_mode_stats(aid,arena_mode,hours,games_count,kd_ratio,parser_version)VALUES(1,'overall',NULL,0,99,5),(2,'teamFight',0,1,99,5),(3,'teamFight',NULL,10,0,5),(4,'teamFight',50,10.5,NULL,5),(5,'teamFight',100,100,99,4);").unwrap();
        let input = parse_average(&[json!({"mode":"teamFight"})]).unwrap();
        let result = average(&mut db, &input).unwrap();
        assert_eq!(result["sampleN"], 2);
        assert_eq!(
            result["metrics"]["kd_ratio"],
            json!({"value":0.0,"count":1,"reason":null})
        );
        assert_eq!(result["population"]["scannedAccounts"], 1);
        assert_eq!(result["population"]["playedAccounts"]["teamFight"], 2);
        assert_eq!(result["coverage"]["kd_ratio"], 0.5);
        assert_eq!(result["bounds"]["hours"], json!({"min":50.0,"max":50.0}));
    }

    #[test]
    fn malformed_numeric_values_are_missing_evidence_instead_of_errors() {
        let mut db = database();
        db.execute_batch("INSERT INTO arena_mode_stats(aid,arena_mode,hours,games_count,kd_ratio,win_rate,headshot_rate,parser_version)VALUES(1,'overall','bad',10,'bad',X'01',1e999,5),(2,'overall',10,10,-1,0,0,5);").unwrap();
        let input = parse_average(&[json!({"mode":"overall"})]).unwrap();
        let result = average(&mut db, &input).unwrap();
        assert_eq!(result["sampleN"], 2);
        assert_eq!(result["metrics"]["kd_ratio"]["count"], 1);
        assert_eq!(result["metrics"]["kd_ratio"]["value"], -1.0);
        assert_eq!(result["metrics"]["win_rate"]["count"], 1);
        assert_eq!(result["metrics"]["headshot_rate"]["count"], 1);
        let input = parse_cohort(&[json!(1), json!("overall")]).unwrap();
        assert!(cohort(&mut db, &input).is_ok());
        db.execute_batch("UPDATE arena_mode_stats SET games_count='bad' WHERE aid=1")
            .unwrap();
        assert_eq!(
            cohort(&mut db, &input).unwrap()["reason"],
            "target_unavailable"
        );
    }
}
