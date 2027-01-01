mod achievement_publication;
mod arena;
mod baseline;
mod nickname_index;
mod persistent_prepared;
mod persistent_snapshot;
mod population;
mod seasonal;
mod seasonal_achievement_baseline;
mod seasonal_population;
#[path = "../../shared/stats_json.rs"]
mod stats_json;

use rusqlite::{Connection, OpenFlags};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use std::env;
use std::io::{self, BufRead, Write};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const MAX_FRAME: usize = 65_536;
const TARGET: usize = 20;
const MAX_VECTOR_BYTES: usize = 128 * 1024 * 1024;
const MEMORY_LIMIT_ERROR: &str = "Cohort exceeds 128 MiB computation budget";
const PERCENTAGES: [u32; 4] = [10, 15, 20, 30];
const METRICS: [&str; 7] = [
    "kd_ratio",
    "pmc_kd_ratio",
    "kills_per_raid",
    "killed_pmc_per_raid",
    "pmc_survival_rate",
    "longest_win_streak",
    "level",
];
// SQLite can probe the exclusion table's rowid directly. IS NOT TRUE also
// keeps non-matches when an imported exclusion list contains a NULL.
const REGULAR_ELIGIBLE: &str = "hours > 0 AND pmc_raids > 0 AND aid != ?1 AND pvp_stats_known = 1 AND profile_updated_at >= ?2 AND (players.aid IN (SELECT aid FROM excluded_players)) IS NOT TRUE";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    version: u32,
    id: u64,
    args: [Job; 1],
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Job {
    kind: String,
    #[serde(default)]
    mode: String,
    args: Vec<Value>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Regular,
    Pve,
}

impl Mode {
    fn as_str(self) -> &'static str {
        match self {
            Self::Regular => "regular",
            Self::Pve => "pve",
        }
    }

    fn source(self) -> (&'static str, &'static str) {
        match self {
            Self::Regular => ("players", "idx_players_cohort"),
            Self::Pve => ("mode_players", "idx_mode_players_cohort"),
        }
    }
}

struct Input {
    mode: Mode,
    recent: bool,
    hours: f64,
    raids: f64,
    aid: i64,
    dimension: String,
    median: bool,
    player: [Option<f64>; 7],
}

impl Input {
    fn parse(job: &Job) -> Result<Self, String> {
        let mode = match job.mode.as_str() {
            "regular" => Mode::Regular,
            "pve" => Mode::Pve,
            _ => return Err("Only Regular and PvE cohorts are supported".into()),
        };
        if !(3..=7).contains(&job.args.len()) {
            return Err("Expected 3 to 7 cohort arguments".into());
        }
        let number = |index: usize| {
            job.args[index]
                .as_f64()
                .filter(|n| n.is_finite())
                .ok_or_else(|| "Cohort centers must be finite numbers".to_string())
        };
        let hours = number(0)?;
        let raids = number(1)?;
        let aid = job.args[2]
            .as_i64()
            .filter(|n| *n > 0 && *n <= 9_007_199_254_740_991)
            .ok_or_else(|| "Invalid excluded account ID".to_string())?;
        let dimension = match job.args.get(3) {
            None | Some(Value::Null) => "hours",
            Some(value) => value.as_str().ok_or("Invalid dimension")?,
        };
        if !["hours", "pmc_raids"].contains(&dimension) {
            return Err("Invalid dimension".into());
        }
        let statistic = match job.args.get(4) {
            None | Some(Value::Null) => "trimmed_mean",
            Some(value) => value.as_str().ok_or("Invalid statistic")?,
        };
        if !["median", "trimmed_mean"].contains(&statistic) {
            return Err("Invalid statistic".into());
        }
        let period = match job.args.get(5) {
            None | Some(Value::Null) => "all",
            Some(value) => value.as_str().ok_or("Invalid period")?,
        };
        if !["all", "90d"].contains(&period) {
            return Err("Invalid period".into());
        }
        if job
            .args
            .get(6)
            .is_some_and(|metrics| !metrics.is_null() && !metrics.is_object())
        {
            return Err("Invalid player metrics".into());
        }
        let player = std::array::from_fn(|index| {
            job.args
                .get(6)
                .and_then(|m| m.get(METRICS[index]))
                .and_then(Value::as_f64)
                .filter(|n| n.is_finite() && *n >= 0.0)
        });
        Ok(Self {
            mode,
            recent: period == "90d",
            hours,
            raids,
            aid,
            dimension: dimension.into(),
            median: statistic == "median",
            player,
        })
    }
}

#[derive(Clone, Copy)]
struct Bounds {
    min: f64,
    max: f64,
}

impl Bounds {
    fn json(self) -> Value {
        json!({ "min": self.min, "max": self.max })
    }
}

fn bounds(center: f64, percent: u32, hours: bool) -> Bounds {
    let ratio = f64::from(percent) / 100.0;
    let epsilon = 1e-9 * center.abs().max(1.0);
    let scale = if hours { 10.0 } else { 1.0 };
    let maximum = ((center * (1.0 + ratio) - epsilon) * scale).ceil() / scale;
    Bounds {
        min: (((center * (1.0 - ratio) + epsilon) * scale).floor() / scale).max(0.0),
        max: if hours && maximum == 0.0 {
            0.0
        } else {
            maximum
        },
    }
}

struct Population {
    n: usize,
    sorted: bool,
    hours: Option<Bounds>,
    raids: Option<Bounds>,
    values: [Vec<f64>; 7],
}

impl Population {
    fn empty() -> Self {
        Self {
            n: 0,
            sorted: false,
            hours: None,
            raids: None,
            values: std::array::from_fn(|_| Vec::new()),
        }
    }
    fn include_range(current: &mut Option<Bounds>, value: f64) {
        match current {
            Some(range) => {
                range.min = range.min.min(value);
                range.max = range.max.max(value);
            }
            None => {
                *current = Some(Bounds {
                    min: value,
                    max: value,
                })
            }
        }
    }
}

// Account for all seven vectors together. A population fallback must fail
// explicitly rather than silently truncate or exhaust the web container.
struct VectorBudget {
    used: usize,
    limit: usize,
}

impl VectorBudget {
    fn release<T>(&mut self, values: &Vec<T>) {
        self.used = self.used.saturating_sub(values.capacity() * size_of::<T>());
    }
    fn push_item<T>(&mut self, values: &mut Vec<T>, value: T) -> Result<(), String> {
        if values.len() == values.capacity() {
            let remaining = self.limit.saturating_sub(self.used) / size_of::<T>();
            if remaining == 0 {
                return Err(MEMORY_LIMIT_ERROR.into());
            }
            let previous_capacity = values.capacity();
            let growth = previous_capacity.max(4).min(remaining);
            values
                .try_reserve_exact(growth)
                .map_err(|_| "Cohort exceeds available memory".to_string())?;
            let bytes = (values.capacity() - previous_capacity)
                .checked_mul(size_of::<T>())
                .ok_or(MEMORY_LIMIT_ERROR)?;
            self.used = self
                .used
                .checked_add(bytes)
                .filter(|used| *used <= self.limit)
                .ok_or(MEMORY_LIMIT_ERROR)?;
        }
        values.push(value);
        Ok(())
    }
}
// Identifiers are selected only by the validated mode enum; no request text is
// interpolated into SQL. Regular retains its existing last-90-days filter.
fn eligibility(input: &Input, cutoff: i64) -> (String, Vec<rusqlite::types::Value>) {
    let mut parameters = vec![rusqlite::types::Value::Integer(input.aid)];
    if input.mode == Mode::Regular {
        parameters.push(rusqlite::types::Value::Integer(cutoff));
        return (REGULAR_ELIGIBLE.into(), parameters);
    }
    let recent = if input.recent {
        parameters.push(rusqlite::types::Value::Integer(cutoff));
        " AND profile_updated_at >= ?2"
    } else {
        ""
    };
    (
        format!(
            "mode = 'pve' AND hours > 0 AND pmc_raids > 0 AND aid != ?1{recent} AND (mode_players.aid IN (SELECT aid FROM excluded_players)) IS NOT TRUE"
        ),
        parameters,
    )
}

fn range_clause(first: usize) -> String {
    range_for_hours(first, "hours")
}

fn range_for_hours(first: usize, column: &str) -> String {
    format!(
        " AND {column} >= ?{first} AND {column} <= ?{} AND pmc_raids >= ?{} AND pmc_raids <= ?{}",
        first + 1,
        first + 2,
        first + 3
    )
}

fn append_range(parameters: &mut Vec<rusqlite::types::Value>, input: &Input, percent: u32) {
    let h = bounds(input.hours, percent, true);
    let r = bounds(input.raids, percent, false);
    parameters.extend([h.min, h.max, r.min, r.max].map(rusqlite::types::Value::Real));
}

fn projection(mode: Mode) -> String {
    let pmc_kd = if mode == Mode::Pve {
        "CASE WHEN pvp_stats_known = 1 THEN pmc_kd_ratio END"
    } else {
        "pmc_kd_ratio"
    };
    format!(
        "hours, pmc_raids, kd_ratio, {pmc_kd}, kills_per_raid, CASE WHEN pvp_stats_known = 1 AND pvp_stats_version = 1 AND pmc_raids > 0 THEN 1.0 * pmc_killed_pmc / pmc_raids END, pmc_survival_rate, longest_win_streak, level"
    )
}

#[cfg(test)]
fn read_population(
    db: &Connection,
    input: &Input,
    cutoff: i64,
    percent: Option<u32>,
) -> Result<Population, String> {
    read_population_limited(db, input, cutoff, percent, MAX_VECTOR_BYTES)
}

fn read_population_limited(
    db: &Connection,
    input: &Input,
    cutoff: i64,
    percent: Option<u32>,
    limit: usize,
) -> Result<Population, String> {
    let (table, index) = input.mode.source();
    let (eligible, mut parameters) = eligibility(input, cutoff);
    let range_sql = if let Some(percent) = percent {
        let clause = range_clause(parameters.len() + 1);
        append_range(&mut parameters, input, percent);
        clause
    } else {
        String::new()
    };
    // PvE peers without known PvP still contribute ordinary metrics. The
    // pmc_kd_ratio metric alone needs known PvP among the direct scalar fields.
    let columns = projection(input.mode);
    // Match the existing covering-index read, avoiding profile JSON/table lookups.
    // In both persistent queries put the range before eligibility: bundled SQLite
    // otherwise seeks from hours > 0 instead of the tighter hours >= ? bound.
    let sql = format!(
        "SELECT {columns} FROM {table} INDEXED BY {index} WHERE 1{range_sql} AND {eligible}"
    );
    let mut statement = db.prepare_cached(&sql).map_err(|e| e.to_string())?;
    let mut rows = statement
        .query(rusqlite::params_from_iter(parameters))
        .map_err(|e| e.to_string())?;
    let mut population = Population::empty();
    let mut budget = VectorBudget { used: 0, limit };
    while let Some(row) = rows.next().map_err(|e| e.to_string())? {
        let hours = row.get::<_, f64>(0).map_err(|e| e.to_string())?;
        let raids = row.get::<_, f64>(1).map_err(|e| e.to_string())?;
        population.n += 1;
        Population::include_range(&mut population.hours, hours);
        Population::include_range(&mut population.raids, raids);
        for index in 0..METRICS.len() {
            if let Some(value) = row
                .get::<_, Option<f64>>(index + 2)
                .map_err(|e| e.to_string())?
            {
                // Survival zero is missing evidence in the existing SQL. Other
                // legacy negative numeric metrics retain their SQL semantics.
                if index == 4 && value <= 0.0 {
                    continue;
                }
                budget.push_item(&mut population.values[index], value)?;
            }
        }
    }
    Ok(population)
}

fn read_with_cache_budget(
    db: &Connection,
    input: &Input,
    cutoff: i64,
    percent: Option<u32>,
    cache: Option<&mut persistent_prepared::Cache>,
) -> Result<Population, String> {
    read_with_cache_budget_limit(db, input, cutoff, percent, cache, MAX_VECTOR_BYTES)
}

fn read_with_cache_budget_limit(
    db: &Connection,
    input: &Input,
    cutoff: i64,
    percent: Option<u32>,
    cache: Option<&mut persistent_prepared::Cache>,
    limit: usize,
) -> Result<Population, String> {
    let Some(cache) = cache else {
        return read_population_limited(db, input, cutoff, percent, limit);
    };
    let held = cache.capacity_bytes();
    let result = read_population_limited(db, input, cutoff, percent, limit.saturating_sub(held));
    // Keep the previous legacy capacity available even for large matches or
    // unusual fallback populations. The failed scan has released its vectors.
    if held > 0
        && result
            .as_ref()
            .is_err_and(|e| e == MEMORY_LIMIT_ERROR || e == "Cohort exceeds available memory")
    {
        cache.clear();
        return read_population_limited(db, input, cutoff, percent, limit);
    }
    result
}

enum Window {
    Matched(u32),
    Insufficient(i64),
}

// Check feasibility at the widest range first. Sparse profiles then need
// just one scan, and Arena gets the exact count for an insufficient group.
// LIMIT applies inside the aggregate, never to the metrics themselves.
fn select_window(
    db: &Connection,
    query: &str,
    mut parameters: Vec<rusqlite::types::Value>,
    mut append: impl FnMut(&mut Vec<rusqlite::types::Value>, u32),
) -> Result<Window, String> {
    let sql = format!("SELECT count(*) FROM ({query} LIMIT {TARGET})");
    let mut statement = db.prepare_cached(&sql).map_err(|e| e.to_string())?;
    let base = parameters.len();
    let mut probe = |percent| {
        parameters.truncate(base);
        append(&mut parameters, percent);
        statement
            .query_row(rusqlite::params_from_iter(&parameters), |row| {
                row.get::<_, i64>(0)
            })
            .map_err(|e| e.to_string())
    };
    let (&widest, narrower) = PERCENTAGES.split_last().unwrap();
    let count = probe(widest)?;
    if count < TARGET as i64 {
        return Ok(Window::Insufficient(count));
    }
    for &percent in narrower {
        if probe(percent)? == TARGET as i64 {
            return Ok(Window::Matched(percent));
        }
    }
    Ok(Window::Matched(widest))
}

impl Window {
    fn percent(self) -> Option<u32> {
        match self {
            Self::Matched(percent) => Some(percent),
            Self::Insufficient(_) => None,
        }
    }
}

fn selected_percent(db: &Connection, input: &Input, cutoff: i64) -> Result<Option<u32>, String> {
    let (table, index) = input.mode.source();
    let (eligible, mut sql_parameters) = eligibility(input, cutoff);
    let widest = PERCENTAGES[PERCENTAGES.len() - 1];
    let broad = range_clause(sql_parameters.len() + 1);
    append_range(&mut sql_parameters, input, widest);
    let mut cases = String::new();
    for (class, percent) in PERCENTAGES
        .into_iter()
        .enumerate()
        .take(PERCENTAGES.len() - 1)
    {
        let start = sql_parameters.len() + 1;
        cases.push_str(&format!(
            " WHEN hours >= ?{start} AND hours <= ?{} AND pmc_raids >= ?{} AND pmc_raids <= ?{} THEN {class}",
            start + 1, start + 2, start + 3
        ));
        append_range(&mut sql_parameters, input, percent);
    }
    // Classify each eligible row by its smallest window. SQLite's CASE skips
    // wider checks after a match. The narrow class wins as soon as it reaches
    // the threshold; a sparse request still scans the widest window once.
    let other = PERCENTAGES.len() - 1;
    let sql = format!(
        "SELECT CASE{cases} ELSE {other} END FROM {table} INDEXED BY {index} WHERE 1{broad} AND {eligible}"
    );
    let mut statement = db.prepare_cached(&sql).map_err(|error| error.to_string())?;
    let mut rows = statement
        .query(rusqlite::params_from_iter(sql_parameters))
        .map_err(|error| error.to_string())?;
    let mut counts = [0usize; PERCENTAGES.len()];
    while let Some(row) = rows.next().map_err(|error| error.to_string())? {
        let class: u8 = row.get(0).map_err(|error| error.to_string())?;
        counts[usize::from(class)] += 1;
        if counts[0] == TARGET {
            return Ok(Some(PERCENTAGES[0]));
        }
    }
    let mut accumulated = 0;
    for (percent, count) in PERCENTAGES.into_iter().zip(counts) {
        accumulated += count;
        if accumulated >= TARGET {
            return Ok(Some(percent));
        }
    }
    Ok(None)
}

// Only the middle one or two values need to be ordered for a median.
// Keep the full sort for trimmed means to preserve the summation order.
fn middle_values(values: &mut [f64]) -> &[f64] {
    let n = values.len();
    if n < 2 {
        return values;
    }
    let mid = n / 2;
    let (lower, _, _) = values.select_nth_unstable_by(mid, f64::total_cmp);
    if n.is_multiple_of(2) {
        let (max, _) = lower
            .iter()
            .enumerate()
            .max_by(|a, b| a.1.total_cmp(b.1))
            .unwrap();
        lower.swap(max, mid - 1);
    }
    &values[(n - 1) / 2..=mid]
}

fn average(sorted: &[f64], median: bool) -> Option<f64> {
    let n = sorted.len();
    if n == 0 {
        return None;
    }
    let (offset, count) = if median {
        ((n - 1) / 2, 2 - n % 2)
    } else {
        let trim = if n >= TARGET {
            (n as f64 * 0.05).floor() as usize
        } else {
            0
        };
        (trim, n - 2 * trim)
    };
    // Neumaier compensated summation follows modern SQLite AVG for numeric
    // inputs; cross-runtime parity tests permit only floating roundoff.
    let mut sum: f64 = 0.0;
    let mut error: f64 = 0.0;
    for value in &sorted[offset..offset + count] {
        let next = sum + value;
        error += if sum.abs() > value.abs() {
            (sum - next) + value
        } else {
            (value - next) + sum
        };
        sum = next;
    }
    let result = (if error.is_finite() { sum + error } else { sum }) / count as f64;
    result.is_finite().then_some(result)
}

fn result(
    input: &Input,
    percent: u32,
    mut population: Population,
    strategy: &str,
    reason: Option<&str>,
) -> Value {
    let h = bounds(input.hours, percent, true);
    let r = bounds(input.raids, percent, false);
    let mut averages = Map::new();
    let mut percentiles = Map::new();
    for (index, metric) in METRICS.iter().enumerate() {
        let values = &mut population.values[index];
        if !input.median && !population.sorted {
            values.sort_unstable_by(f64::total_cmp);
        }
        let n = values.len();
        let (below, equal) = if let Some(player) = input.player[index] {
            if input.median {
                values.iter().fold((0usize, 0usize), |(below, equal), &v| {
                    (
                        below + usize::from(v < player),
                        equal + usize::from(v == player),
                    )
                })
            } else {
                let below = values.partition_point(|n| *n < player);
                let upper = values.partition_point(|n| *n <= player);
                (below, upper - below)
            }
        } else {
            (0, 0)
        };
        let percentile = if input.player[index].is_some() && n >= TARGET {
            Some(
                ((below as f64 + (equal as f64 - 1.0) / 2.0) / (n - 1) as f64 * 100.0)
                    .clamp(0.0, 100.0),
            )
        } else {
            None
        };
        let required = if strategy == "population" || index == 4 {
            1
        } else {
            TARGET
        };
        let value = if n >= required {
            let ordered = if input.median && !population.sorted {
                middle_values(values)
            } else {
                values.as_slice()
            };
            average(ordered, input.median)
        } else {
            None
        };
        averages.insert((*metric).into(), json!({ "value": value, "count": n }));
        percentiles.insert(
            (*metric).into(),
            json!({ "percentile": percentile, "count": n, "below": below, "equal": equal }),
        );
    }
    let sufficient = reason.is_none()
        && if strategy == "population" {
            population.n > 0
        } else {
            population.n >= TARGET
        };
    let resolved_reason = reason.or(if sufficient {
        None
    } else {
        Some("insufficient_cohort")
    });
    json!({
        "mode": input.mode.as_str(), "cycleId": "persistent", "aid": input.aid,
        "identity": { "aid": input.aid, "mode": input.mode.as_str(), "cycleId": "persistent" },
        "center": if input.dimension == "hours" { input.hours } else { input.raids },
        "dimension": input.dimension,
        "bounds": if input.dimension == "hours" { h.json() } else { r.json() },
        "axes": { "hours": { "center": input.hours, "bounds": h.json() }, "pmcRaids": { "center": input.raids, "bounds": r.json() } },
        "actualRanges": { "hours": population.hours.map(Bounds::json), "pmcRaids": population.raids.map(Bounds::json), "raids": population.raids.map(Bounds::json) },
        "target": TARGET, "required": TARGET, "targetN": TARGET, "twoDimensional": true,
        "strategy": strategy, "percent": percent, "n": population.n,
        "quality": if sufficient { "sufficient" } else { "unavailable" },
        "reliability": if sufficient { "sufficient" } else { "insufficient" },
        "reason": resolved_reason, "averages": averages, "percentiles": percentiles,
        "ranges": { "hours": { "min": h.min, "max": h.max, "percent": percent }, "pmcRaids": { "min": r.min, "max": r.max, "percent": percent }, "raids": { "min": r.min, "max": r.max, "percent": percent } }
    })
}

#[cfg(test)]
fn compute(db: &mut Connection, input: &Input) -> Result<Value, String> {
    compute_cached(db, input, None)
}

fn compute_cached(
    db: &mut Connection,
    input: &Input,
    cache: Option<&mut persistent_prepared::Cache>,
) -> Result<Value, String> {
    let cutoff = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|e| e.to_string())?
        .as_millis() as i64
        - 90 * 86_400_000;
    compute_at(db, input, cutoff, cache)
}

fn compute_at(
    db: &mut Connection,
    input: &Input,
    cutoff: i64,
    mut cache: Option<&mut persistent_prepared::Cache>,
) -> Result<Value, String> {
    if input.hours <= 0.0 || input.raids <= 0.0 {
        return Ok(result(
            input,
            30,
            Population::empty(),
            "matched",
            Some("no_activity"),
        ));
    }
    // Count, selection, metrics and tombstones see one consistent WAL snapshot.
    let transaction = db.transaction().map_err(|e| e.to_string())?;
    // Dense cohorts already have enough peers at the minimum radius. Seek
    // straight to that interval and use its rows instead of classifying a
    // prefix of the 30% window and then reading the same peers again.
    let smallest = Some(PERCENTAGES[0]);
    let narrow =
        read_with_cache_budget(&transaction, input, cutoff, smallest, cache.as_deref_mut())?;
    let (percent, population) = if narrow.n >= TARGET {
        (smallest, narrow)
    } else {
        drop(narrow);
        let percent = selected_percent(&transaction, input, cutoff)?;
        let population = if percent.is_none() {
            if let Some(prepared) = cache
                .as_deref_mut()
                .and_then(|cache| cache.read(&transaction, input, cutoff))
            {
                prepared
            } else {
                let cold = read_with_cache_budget(
                    &transaction,
                    input,
                    cutoff,
                    None,
                    cache.as_deref_mut(),
                )?;
                if let Some(cache) = cache {
                    cache.observe(input, &cold);
                }
                cold
            }
        } else {
            read_with_cache_budget(&transaction, input, cutoff, percent, cache)?
        };
        (percent, population)
    };
    transaction.commit().map_err(|e| e.to_string())?;
    Ok(result(
        input,
        percent.unwrap_or(30),
        population,
        if percent.is_some() {
            "matched"
        } else {
            "population"
        },
        None,
    ))
}

fn open_path(path: String) -> Result<Connection, String> {
    let db = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|e| e.to_string())?;
    db.busy_timeout(Duration::from_millis(250))
        .map_err(|e| e.to_string())?;
    Ok(db)
}

#[derive(Default)]
struct Databases {
    fallback: persistent_prepared::Cache,
    arena_ready: bool,
    population_ready: [bool; 2],
    players: Option<Connection>,
    progression: Option<Connection>,
    seasonal_ready: bool,
    seasonal_population_ready: bool,
}

impl Databases {
    fn players(&mut self) -> Result<&mut Connection, String> {
        if self.players.is_none() {
            self.fallback = persistent_prepared::Cache::default();
            self.players = Some(open_path(
                env::var("SQLITE_PATH")
                    .ok()
                    .filter(|path| !path.is_empty())
                    .unwrap_or_else(|| "/data/players.db".into()),
            )?);
        }
        Ok(self.players.as_mut().unwrap())
    }
    fn arena(&mut self) -> Result<&mut Connection, String> {
        if !self.arena_ready {
            if !arena::ready(self.players()?) {
                self.players = None;
                self.fallback = persistent_prepared::Cache::default();
                self.population_ready = [false; 2];
                return Err("Arena storage schema is unavailable".into());
            }
            self.arena_ready = true;
        }
        self.players()
    }
    fn population(&mut self, mode: &str) -> Result<&mut Connection, String> {
        let index = match mode {
            "regular" => 0,
            "pve" => 1,
            _ => return Err("Unsupported population mode".into()),
        };
        if !self.population_ready[index] {
            if !population::ready(self.players()?, mode) {
                self.players = None;
                self.fallback = persistent_prepared::Cache::default();
                self.arena_ready = false;
                self.population_ready = [false; 2];
                return Err("Population storage schema is unavailable".into());
            }
            if !self.population_ready.iter().any(|ready| *ready) {
                // Optional eponymous array virtual table, scoped to this connection.
                // Failure leaves the existing SQLite population path available.
                let _ = rusqlite::vtab::array::load_module(self.players()?);
            }
            self.population_ready[index] = true;
        }
        self.players()
    }
    fn progression_raw(&mut self) -> Result<&mut Connection, String> {
        if self.progression.is_none() {
            let path = env::var("PROGRESSION_SQLITE_PATH")
                .ok()
                .filter(|p| !p.is_empty())
                .or_else(|| {
                    env::var("PROGRESSION_DB_PATH")
                        .ok()
                        .filter(|p| !p.is_empty())
                })
                .unwrap_or_else(|| "/data/progression.db".into());
            let db = open_path(path)?;
            self.progression = Some(db);
        }
        Ok(self.progression.as_mut().unwrap())
    }
    fn progression(&mut self) -> Result<&mut Connection, String> {
        if !self.seasonal_ready {
            if !seasonal::ready(self.progression_raw()?) {
                self.progression = None;
                self.seasonal_population_ready = false;
                return Err("Seasonal storage schema is unavailable".into());
            }
            self.seasonal_ready = true;
        }
        self.progression_raw()
    }
    fn seasonal_population(&mut self) -> Result<&mut Connection, String> {
        if !self.seasonal_population_ready {
            if !seasonal_population::ready(self.progression_raw()?) {
                self.progression = None;
                self.seasonal_ready = false;
                return Err("Seasonal population storage schema is unavailable".into());
            }
            self.seasonal_population_ready = true;
        }
        self.progression_raw()
    }
}
// Next sends one metric-series job shape. Reuse the native HTTP jobs so
// the two entry points cannot drift in their bucket math or schema checks.
fn metric_series_job(job: &mut Job) -> Result<(), String> {
    let [input] = job.args.as_slice() else {
        return Err("Expected one metric series input".into());
    };
    match input["mode"].as_str() {
        Some("seasonal") => job.kind = "seasonal_metrics".into(),
        Some(mode @ ("regular" | "pve")) if input["cycleId"] == "persistent" => {
            job.kind = "persistent_metrics".into();
            job.mode = mode.into();
            job.args = vec![input["statistic"].clone(), input["period"].clone()];
        }
        _ => return Err("Invalid metric series identity".into()),
    }
    Ok(())
}

#[path = "../../shared/native_worker_contract.rs"]
mod worker_contract;

fn handle(frame: &[u8], databases: &mut Databases) -> Value {
    let raw: Value = match serde_json::from_slice(frame) {
        Ok(value) => value,
        Err(_) => return json!({ "id": null, "error": "Invalid JSON request" }),
    };
    let id = raw.get("id").and_then(Value::as_u64);
    let execute = || -> Result<Value, String> {
        let request: Request =
            serde_json::from_value(raw).map_err(|_| "Invalid request envelope".to_string())?;
        if request.version != 1 || request.id == 0 || request.id > 9_007_199_254_740_991 {
            return Err("Unsupported protocol version or request ID".into());
        }
        let [mut job] = request.args;
        if job.kind == "average_metrics" {
            metric_series_job(&mut job)?;
        }
        // Other vector-using algorithms retain their full existing budget.
        // Do not cool these slots for the ordinary bounded owner/read jobs.
        databases.fallback.before_job(&job.kind);
        let job = &job;
        match job.kind.as_str() {
            "native_worker_contract" if job.args.len() == 1 && job.args[0].as_u64() == Some(1) => {
                Ok(json!(worker_contract::NATIVE_WORKER_CONTRACT))
            }
            "persistent" => {
                let input = Input::parse(job)?;
                databases.players()?;
                compute_cached(
                    databases.players.as_mut().expect("players opened"),
                    &input,
                    Some(&mut databases.fallback),
                )
            }
            "achievement_publication" if job.args.is_empty() => {
                achievement_publication::calculate(databases.players()?, &job.mode)
            }
            "nickname_index_batch" => nickname_index::batch(databases, &job.args),
            "nickname_index" => {
                let db = if job.mode == "seasonal" {
                    databases.progression_raw()?
                } else {
                    databases.players()?
                };
                nickname_index::read(db, &job.mode, &job.args)
            }
            "baseline" => {
                let query = baseline::Query::parse(&job.mode, &job.args)?;
                let Ok(db) = databases.players() else {
                    return Ok(Value::Null);
                };
                match baseline::compute(db, &query) {
                    Err(rusqlite::Error::SqliteFailure(error, Some(message)))
                        if error.extended_code == rusqlite::ffi::SQLITE_ERROR
                            && (message.starts_with("no such table:")
                                || message.starts_with("no such column:")) =>
                    {
                        // Node owns schema initialization and compatibility migrations.
                        Ok(Value::Null)
                    }
                    result => result.map_err(|error| error.to_string()),
                }
            }
            "seasonal_achievement_baseline" => {
                seasonal_achievement_baseline::read(databases.progression_raw()?, &job.args)
            }
            "stored_pvp_snapshot_v2" => persistent_snapshot::stored_pvp(databases, &job.args),
            "persistent_snapshot" => {
                let Some(input) = persistent_snapshot::read(databases, job)? else {
                    return Ok(Value::Null);
                };
                databases.population(input.mode.as_str())?;
                compute_cached(
                    databases.players.as_mut().expect("players opened"),
                    &input,
                    Some(&mut databases.fallback),
                )
            }
            "arena_risk" => arena::risk(databases.arena()?, &job.args),
            "arena" => {
                let input = arena::parse_cohort(&job.args)?;
                let Ok(db) = databases.arena() else {
                    return Ok(Value::Null);
                };
                arena::cohort(db, &input)
            }
            "arena_publication" if job.args.is_empty() => arena::publication(databases.arena()?),
            "arena_population" => {
                let input = arena::parse_average(&job.args)?;
                let Ok(db) = databases.arena() else {
                    return Ok(Value::Null);
                };
                arena::average(db, &input)
            }
            "persistent_publication" => {
                population::publication(databases.population(&job.mode)?, &job.mode, &job.args)
            }
            "persistent_average" => {
                let input = population::parse_average(&job.mode, &job.args)?;
                let Ok(db) = databases.population(&job.mode) else {
                    return Ok(population::unavailable_average(&input));
                };
                let now = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map_err(|error| error.to_string())?
                    .as_millis() as f64;
                population::compute_average(db, &input, now)
            }
            "persistent_metrics" => {
                let input = population::parse_metrics(&job.mode, &job.args)?;
                let Ok(db) = databases.population(&job.mode) else {
                    return Ok(Value::Null);
                };
                let now = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map_err(|error| error.to_string())?
                    .as_millis() as f64;
                population::compute_metrics(db, &input, now)
            }
            "seasonal_publication" => {
                seasonal_population::publication(databases.seasonal_population()?, &job.args)
            }
            "seasonal_average" => {
                let input = seasonal_population::parse(&job.args, false)?;
                let Ok(db) = databases.seasonal_population() else {
                    return Ok(json!({"available":false,"result":null}));
                };
                seasonal_population::average(db, &input)
            }
            "seasonal_metrics" => {
                let input = seasonal_population::parse(&job.args, true)?;
                let Ok(db) = databases.seasonal_population() else {
                    return Ok(Value::Null);
                };
                seasonal_population::metrics(db, &input)
            }
            "seasonal" => {
                let input = seasonal::parse(&job.args)?;
                let Ok(db) = databases.progression() else {
                    return Ok(json!({"available":false,"result":null}));
                };
                seasonal::compute(db, &input)
            }
            _ => Err("Unsupported cohort job".into()),
        }
    };
    match execute() {
        Ok(value) => json!({ "id": id, "result": value }),
        Err(error) => json!({ "id": id, "error": error.chars().take(512).collect::<String>() }),
    }
}

fn serve(reader: &mut impl BufRead, writer: &mut impl Write) -> io::Result<()> {
    let mut database = Databases::default();
    let mut frame = Vec::with_capacity(4096);
    let mut oversized = false;
    loop {
        let available = reader.fill_buf()?;
        if available.is_empty() {
            if !frame.is_empty() || oversized {
                emit(
                    writer,
                    &json!({ "id": null, "error": "Unterminated request frame" }),
                )?;
            }
            return Ok(());
        }
        let newline = available.iter().position(|byte| *byte == b'\n');
        let consumed = newline.map_or(available.len(), |index| index + 1);
        if !oversized {
            if frame.len() + consumed > MAX_FRAME {
                oversized = true;
                frame.clear();
            } else {
                frame.extend_from_slice(&available[..consumed]);
            }
        }
        reader.consume(consumed);
        if newline.is_some() {
            let reply = if oversized {
                json!({ "id": null, "error": "Request frame exceeds 64 KiB" })
            } else {
                handle(&frame, &mut database)
            };
            emit(writer, &reply)?;
            frame.clear();
            oversized = false;
        }
    }
}

fn emit(writer: &mut impl Write, reply: &Value) -> io::Result<()> {
    serde_json::to_writer(&mut *writer, reply)?;
    writer.write_all(b"\n")?;
    writer.flush()
}

fn main() {
    if let Err(error) = serve(&mut io::stdin().lock(), &mut io::stdout().lock()) {
        if error.kind() != io::ErrorKind::BrokenPipe {
            eprintln!("Cohort worker I/O failed: {error}");
        }
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn input() -> Input {
        Input {
            mode: Mode::Regular,
            recent: false,
            hours: 100.0,
            raids: 100.0,
            aid: 1,
            dimension: "hours".into(),
            median: false,
            player: [Some(2.0); 7],
        }
    }

    fn database() -> Connection {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch("CREATE TABLE players (aid INTEGER PRIMARY KEY, hours REAL, pmc_raids INTEGER, pvp_stats_known INTEGER, profile_updated_at INTEGER, kd_ratio REAL, pmc_kd_ratio REAL, kills_per_raid REAL, pmc_survival_rate REAL, longest_win_streak INTEGER, level INTEGER, pvp_stats_version INTEGER, pmc_killed_pmc INTEGER); CREATE TABLE excluded_players (aid INTEGER PRIMARY KEY); CREATE INDEX idx_players_cohort ON players(hours,pmc_raids,pvp_stats_known,profile_updated_at,aid,kd_ratio,pmc_kd_ratio,kills_per_raid,pmc_survival_rate,longest_win_streak,level,pvp_stats_version,pmc_killed_pmc);").unwrap();
        db.execute_batch("CREATE TABLE mode_players (mode TEXT NOT NULL, aid INTEGER NOT NULL, hours REAL, pmc_raids INTEGER, pvp_stats_known INTEGER, profile_updated_at INTEGER, kd_ratio REAL, pmc_kd_ratio REAL, kills_per_raid REAL, pmc_survival_rate REAL, longest_win_streak INTEGER, level INTEGER, pvp_stats_version INTEGER, pmc_killed_pmc INTEGER, PRIMARY KEY(mode,aid)); CREATE INDEX idx_mode_players_cohort ON mode_players(mode,hours,pmc_raids,pvp_stats_known,profile_updated_at,aid,kd_ratio,pmc_kd_ratio,kills_per_raid,pmc_survival_rate,longest_win_streak,level,pvp_stats_version,pmc_killed_pmc);").unwrap();
        db
    }

    #[test]
    fn bounds_preserve_decimal_edges_and_epsilon() {
        let actual = bounds(100.0, 10, true);
        assert_eq!((actual.min, actual.max), (90.0, 110.0));
        let actual = bounds(1.1, 10, true);
        assert_eq!((actual.min, actual.max), (0.9, 1.3));
        let actual = bounds(100.0, 10, false);
        assert_eq!((actual.min, actual.max), (90.0, 110.0));
    }

    #[test]
    fn selection_matches_sorted_middle_with_duplicates_and_signed_zero() {
        let mut values = Vec::new();
        for i in 0..256 {
            let mut sorted = values.clone();
            sorted.sort_unstable_by(f64::total_cmp);
            let mut actual = values.clone();
            assert_eq!(
                average(middle_values(&mut actual), true),
                average(&sorted, true)
            );
            actual.sort_unstable_by(f64::total_cmp);
            assert_eq!(actual, sorted);
            values.push(if i % 5 == 0 {
                -0.0
            } else {
                f64::from((i * 17) % 31 - 15)
            });
        }
    }

    #[test]
    fn median_and_trimming_keep_existing_thresholds() {
        assert_eq!(average(&[1.0, 2.0, 8.0, 90.0], true), Some(5.0));
        assert_eq!(average(&[1.0, 2.0, 8.0], true), Some(2.0));
        assert_eq!(average(&[0.0, 1.0, 2.0], false), Some(1.0));
        let values: Vec<f64> = (0..20).map(f64::from).collect();
        assert_eq!(average(&values, false), Some(9.5));
        assert_eq!(average(&[], false), None);
    }

    #[test]
    fn selection_excludes_owner_bans_old_profiles_and_unknown_pvp() {
        let db = database();
        for aid in 1..=25 {
            db.execute("INSERT INTO players(aid,hours,pmc_raids,pvp_stats_known,profile_updated_at) VALUES (?1,100,100,1,100)", [aid]).unwrap();
        }
        db.execute_batch("INSERT INTO excluded_players VALUES (2); UPDATE players SET profile_updated_at=0 WHERE aid=3; UPDATE players SET pvp_stats_known=0 WHERE aid=4;").unwrap();
        assert_eq!(selected_percent(&db, &input(), 50).unwrap(), Some(10));
        let population = read_population(&db, &input(), 50, Some(10)).unwrap();
        assert_eq!(population.n, 21);
        assert_eq!(selected_percent(&db, &input(), 200).unwrap(), None);
    }

    #[test]
    fn null_and_duplicate_exclusions_do_not_hide_unrelated_peers() {
        let db = database();
        db.execute_batch(
            "DROP TABLE excluded_players;
             CREATE TABLE excluded_players(aid INTEGER);
             INSERT INTO excluded_players VALUES(NULL),(2),(2);
             INSERT INTO players(aid,hours,pmc_raids,pvp_stats_known,profile_updated_at)
               VALUES (1,100,100,1,100),(2,100,100,1,100),(3,100,100,1,100);
             INSERT INTO mode_players(mode,aid,hours,pmc_raids,pvp_stats_known,profile_updated_at)
             SELECT 'pve',aid,hours,pmc_raids,pvp_stats_known,profile_updated_at FROM players;",
        )
        .unwrap();
        for mode in [Mode::Regular, Mode::Pve] {
            let input = Input { mode, ..input() };
            for window in [None, Some(10)] {
                assert_eq!(read_population(&db, &input, 50, window).unwrap().n, 1);
            }
        }
    }

    #[test]
    fn dense_window_skips_outer_band_and_keeps_threshold_fallback() {
        let mut db = database();
        db.execute_batch(
            "WITH RECURSIVE ids(i) AS (VALUES(2) UNION ALL SELECT i+1 FROM ids WHERE i<2069)
             INSERT INTO players(aid,hours,pmc_raids,pvp_stats_known,profile_updated_at)
             SELECT i, CASE WHEN i<2050 THEN 75 ELSE 100 END,100,1,4102444800000 FROM ids;
             INSERT INTO mode_players(mode,aid,hours,pmc_raids,pvp_stats_known,profile_updated_at)
             SELECT 'pve',aid,hours,pmc_raids,pvp_stats_known,profile_updated_at FROM players;",
        )
        .unwrap();
        for mode in [Mode::Regular, Mode::Pve] {
            let input = Input { mode, ..input() };
            db.progress_handler(10_000, Some(|| true)).unwrap();
            let dense = compute(&mut db, &input).unwrap();
            assert_eq!(dense["percent"], 10);
            assert_eq!(dense["n"], 20);
            db.progress_handler(0, None::<fn() -> bool>).unwrap();
            db.execute("INSERT INTO excluded_players VALUES (2050)", [])
                .unwrap();
            let wider = compute(&mut db, &input).unwrap();
            assert_eq!(wider["percent"], 30);
            assert_eq!(wider["n"], 2067);
            db.execute("DELETE FROM excluded_players", []).unwrap();
        }
    }

    #[test]
    fn persistent_ranges_seek_past_the_low_hours_prefix() {
        let mut db = database();
        db.execute_batch(
            "WITH RECURSIVE ids(i) AS (VALUES(2) UNION ALL SELECT i+1 FROM ids WHERE i<2069)
             INSERT INTO players(aid,hours,pmc_raids,pvp_stats_known,profile_updated_at)
             SELECT i, CASE WHEN i<2050 THEN 1 WHEN i<2060 THEN 90 ELSE 110 END, 100, 1, 100 FROM ids;
             INSERT INTO mode_players(mode,aid,hours,pmc_raids,pvp_stats_known,profile_updated_at)
             SELECT 'pve',aid,hours,pmc_raids,pvp_stats_known,profile_updated_at FROM players;",
        )
        .unwrap();
        // Both plans report a covering index. Interrupt a scan of 2,048 irrelevant
        // rows, but allow ample VM steps to seek and read the 20 boundary peers.
        db.progress_handler(10_000, Some(|| true)).unwrap();
        for mode in [Mode::Regular, Mode::Pve] {
            let input = Input { mode, ..input() };
            let percent = selected_percent(&db, &input, 50).unwrap();
            assert_eq!(percent, Some(10));
            let population = read_population(&db, &input, 50, percent).unwrap();
            assert_eq!(population.n, 20);
            let hours = population.hours.unwrap();
            assert_eq!((hours.min, hours.max), (90.0, 110.0));
        }
    }

    #[test]
    fn exact_threshold_and_larger_windows_keep_order_in_both_modes() {
        let db = database();
        for mode in [Mode::Regular, Mode::Pve] {
            let input = Input { mode, ..input() };
            let (table, _) = mode.source();
            for aid in 2..=20 {
                let sql = if mode == Mode::Regular {
                    format!(
                        "INSERT INTO {table}(aid,hours,pmc_raids,pvp_stats_known,profile_updated_at) VALUES (?1,110,110,1,100)"
                    )
                } else {
                    format!(
                        "INSERT INTO {table}(mode,aid,hours,pmc_raids,pvp_stats_known,profile_updated_at) VALUES ('pve',?1,110,110,0,100)"
                    )
                };
                db.execute(&sql, [aid]).unwrap();
            }
            assert_eq!(selected_percent(&db, &input, 50).unwrap(), None);
            let add = if mode == Mode::Regular {
                format!(
                    "INSERT INTO {table}(aid,hours,pmc_raids,pvp_stats_known,profile_updated_at) VALUES (21,?1,?1,1,100)"
                )
            } else {
                format!(
                    "INSERT INTO {table}(mode,aid,hours,pmc_raids,pvp_stats_known,profile_updated_at) VALUES ('pve',21,?1,?1,0,100)"
                )
            };
            for (bounds, expected) in [(110, 10), (115, 15), (120, 20), (130, 30)] {
                db.execute(&add, [bounds]).unwrap();
                assert_eq!(selected_percent(&db, &input, 50).unwrap(), Some(expected));
                db.execute(&format!("DELETE FROM {table} WHERE aid = 21"), [])
                    .unwrap();
            }
        }
    }

    #[test]
    fn result_keeps_nulls_sparse_survival_and_percentile_ties() {
        let mut population = Population::empty();
        population.n = 20;
        population.values[0] = vec![2.0; 20];
        population.values[4] = vec![50.0];
        let answer = result(&input(), 10, population, "matched", None);
        assert_eq!(answer["percentiles"]["kd_ratio"]["percentile"], 50.0);
        assert_eq!(answer["averages"]["pmc_survival_rate"]["value"], 50.0);
        assert!(answer["averages"]["level"]["value"].is_null());
        assert!(answer["percentiles"]["pmc_survival_rate"]["percentile"].is_null());
        assert_eq!(answer["identity"]["cycleId"], "persistent");
    }

    #[test]
    fn input_rejects_unsupported_modes_and_invalid_identifiers() {
        let job = Job {
            kind: "persistent".into(),
            mode: "arena".into(),
            args: vec![json!(100), json!(100), json!(1)],
        };
        assert!(Input::parse(&job).is_err());
        let job = Job {
            mode: "regular".into(),
            args: vec![json!(100), json!(100), json!(-1)],
            ..job
        };
        assert!(Input::parse(&job).is_err());
    }

    #[test]
    fn malformed_and_oversized_frames_are_bounded_and_do_not_stop_stream() {
        let mut frames = vec![b'x'; MAX_FRAME + 1];
        frames.extend_from_slice(b"\nnot json\n{\"version\":2,\"id\":5,\"args\":[{\"kind\":\"persistent\",\"mode\":\"regular\",\"args\":[1,1,1]}]}\n");
        let mut output = Vec::new();
        serve(&mut io::Cursor::new(frames), &mut output).unwrap();
        let replies: Vec<Value> = String::from_utf8(output)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(replies.len(), 3);
        assert!(replies.iter().all(|reply| reply["error"].is_string()));
        assert_eq!(replies[2]["id"], 5);
    }
    #[test]
    fn reading_preserves_sparse_metrics_versions_and_sql_ratio() {
        let db = database();
        db.execute_batch("INSERT INTO players VALUES (2,100,100,1,100,-1,2,3,0,4,5,1,20); INSERT INTO players VALUES (3,100,100,1,100,10,2,3,50,4,5,0,20);").unwrap();
        let population = read_population(&db, &input(), 50, None).unwrap();
        assert_eq!(population.n, 2);
        assert_eq!(population.values[0], vec![-1.0, 10.0]);
        assert_eq!(population.values[3], vec![0.2]);
        assert_eq!(population.values[4], vec![50.0]);
        let answer = result(&input(), 30, population, "population", None);
        assert_eq!(answer["averages"]["kd_ratio"]["value"], 4.5);
        assert_eq!(answer["averages"]["killed_pmc_per_raid"]["value"], 0.2);
        assert_eq!(answer["actualRanges"]["hours"]["min"], 100.0);
        assert_eq!(answer["quality"], "sufficient");
    }

    #[test]
    fn zero_activity_returns_unavailable_without_sql_queries() {
        let mut db = Connection::open_in_memory().unwrap();
        let mut input = input();
        input.raids = 0.0;
        let answer = compute(&mut db, &input).unwrap();
        assert_eq!(answer["reason"], "no_activity");
        assert_eq!(answer["strategy"], "matched");
        assert_eq!(answer["n"], 0);
        assert!(answer["actualRanges"]["hours"].is_null());
        assert!(answer["averages"]["kd_ratio"]["value"].is_null());
    }

    #[test]
    fn parsing_sanitizes_metrics_without_coercing_strings_or_negative_values() {
        let job: Job = serde_json::from_value(json!({ "kind":"persistent", "mode":"regular", "args":[100,100,1,"hours","median","90d",{"kd_ratio":"2", "pmc_kd_ratio":-1, "level":0}] })).unwrap();
        let input = Input::parse(&job).unwrap();
        assert_eq!(input.player[0], None);
        assert_eq!(input.player[1], None);
        assert_eq!(input.player[6], Some(0.0));
        let job: Job = serde_json::from_value(
            json!({ "kind":"persistent", "mode":"regular", "args":[100,100,1,123] }),
        )
        .unwrap();
        assert!(Input::parse(&job).is_err());
    }
    #[test]
    fn vector_budget_counts_all_capacities_and_rejects_without_truncation() {
        let mut budget = VectorBudget {
            used: 0,
            limit: 4 * size_of::<f64>(),
        };
        let mut first = Vec::new();
        let mut second = Vec::new();
        for value in 0..4 {
            budget.push_item(&mut first, f64::from(value)).unwrap();
        }
        assert_eq!(budget.used, 4 * size_of::<f64>());
        assert_eq!(
            budget.push_item(&mut first, 4.0).unwrap_err(),
            MEMORY_LIMIT_ERROR
        );
        assert_eq!(
            budget.push_item(&mut second, 1.0).unwrap_err(),
            MEMORY_LIMIT_ERROR
        );
        assert_eq!(first, vec![0.0, 1.0, 2.0, 3.0]);
        assert!(second.is_empty());
    }

    #[test]
    fn null_optional_arguments_restore_javascript_undefined_defaults() {
        let job: Job = serde_json::from_value(
            json!({ "kind":"persistent", "mode":"regular", "args":[100,100,1,null,null,null] }),
        )
        .unwrap();
        let input = Input::parse(&job).unwrap();
        assert_eq!(input.dimension, "hours");
        assert!(!input.median);
    }
    #[test]
    fn zero_bounds_preserve_typescript_axis_signed_zero_behavior() {
        assert!(bounds(0.0, 30, true).max.is_sign_positive());
        assert!(bounds(0.0, 30, false).max.is_sign_negative());
        assert_eq!(
            serde_json::to_string(&bounds(0.0, 30, false).json()).unwrap(),
            "{\"max\":-0.0,\"min\":0.0}"
        );
    }
    #[test]
    fn pve_selection_isolates_modes_with_equal_account_ids_and_tombstones() {
        let db = database();
        db.execute_batch("INSERT INTO players(aid,hours,pmc_raids,pvp_stats_known,profile_updated_at,kd_ratio) VALUES (2,100,100,1,100,99); INSERT INTO mode_players(mode,aid,hours,pmc_raids,pvp_stats_known,profile_updated_at,kd_ratio) VALUES ('pve',1,100,100,0,100,999),('pve',2,100,100,0,100,2),('arena',2,100,100,1,100,999),('pve',3,100,100,0,100,999); INSERT INTO excluded_players VALUES (3);").unwrap();
        let pve = Input {
            mode: Mode::Pve,
            ..input()
        };
        let population = read_population(&db, &pve, 50, None).unwrap();
        assert_eq!(population.n, 1);
        assert_eq!(population.values[0], vec![2.0]);
        let answer = result(&pve, 30, population, "population", None);
        assert_eq!(answer["identity"]["mode"], "pve");
        assert_eq!(answer["mode"], "pve");
        let population = read_population(&db, &input(), 50, None).unwrap();
        assert_eq!(population.n, 1);
        assert_eq!(population.values[0], vec![99.0]);
    }

    #[test]
    fn pve_all_includes_old_and_undated_profiles_while_90d_filters_them() {
        let db = database();
        db.execute_batch("INSERT INTO mode_players(mode,aid,hours,pmc_raids,pvp_stats_known,profile_updated_at) VALUES ('pve',2,100,100,0,0),('pve',3,100,100,0,NULL),('pve',4,100,100,0,100);").unwrap();
        let mut pve = Input {
            mode: Mode::Pve,
            ..input()
        };
        assert_eq!(read_population(&db, &pve, 50, None).unwrap().n, 3);
        pve.recent = true;
        assert_eq!(read_population(&db, &pve, 50, None).unwrap().n, 1);
        assert_eq!(read_population(&db, &pve, 50, Some(10)).unwrap().n, 1);
        for aid in 5..=23 {
            db.execute("INSERT INTO mode_players(mode,aid,hours,pmc_raids,pvp_stats_known,profile_updated_at) VALUES ('pve',?1,100,100,0,0)", [aid]).unwrap();
        }
        assert_eq!(selected_percent(&db, &pve, 50).unwrap(), None);
        pve.recent = false;
        assert_eq!(selected_percent(&db, &pve, 50).unwrap(), Some(10));
    }

    #[test]
    fn pve_unknown_pvp_is_eligible_for_ordinary_metrics_only() {
        let db = database();
        db.execute_batch("INSERT INTO mode_players VALUES ('pve',2,100,100,0,100,2,20,3,50,4,5,1,20),('pve',3,100,100,1,100,4,4,3,50,4,5,0,20),('pve',4,100,100,1,100,6,6,3,50,4,5,1,20);").unwrap();
        let pve = Input {
            mode: Mode::Pve,
            ..input()
        };
        let population = read_population(&db, &pve, 50, None).unwrap();
        assert_eq!(population.n, 3);
        assert_eq!(population.values[0], vec![2.0, 4.0, 6.0]);
        assert_eq!(population.values[1], vec![4.0, 6.0]);
        assert_eq!(population.values[3], vec![0.2]);
        assert_eq!(population.values[4], vec![50.0; 3]);
        let answer = result(&pve, 30, population, "population", None);
        assert_eq!(answer["averages"]["kd_ratio"]["count"], 3);
        assert_eq!(answer["averages"]["pmc_kd_ratio"]["count"], 2);
        assert_eq!(answer["averages"]["killed_pmc_per_raid"]["count"], 1);
    }

    #[test]
    fn pve_null_period_defaults_to_all() {
        let job: Job = serde_json::from_value(
            json!({ "kind":"persistent", "mode":"pve", "args":[100,100,1,null,null,null] }),
        )
        .unwrap();
        let input = Input::parse(&job).unwrap();
        assert!(input.mode == Mode::Pve);
        assert!(!input.recent);
        assert_eq!(input.dimension, "hours");
        assert!(!input.median);
    }
    #[test]
    fn failed_arena_readiness_is_uncached_but_later_query_errors_propagate() {
        let mut databases = Databases {
            players: Some(Connection::open_in_memory().unwrap()),
            ..Databases::default()
        };
        assert!(databases.arena().is_err());
        assert!(databases.players.is_none());
        assert!(!databases.arena_ready);
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch("CREATE TABLE arena_mode_stats(aid INTEGER,arena_mode TEXT,hours REAL,games_count INTEGER,kd_ratio REAL,win_rate REAL,headshot_rate REAL,kills_per_match REAL,damage_per_match REAL,parser_version INTEGER);CREATE TABLE excluded_players(aid INTEGER);").unwrap();
        databases.players = Some(db);
        assert!(databases.arena().is_ok());
        assert!(databases.arena_ready);
        databases
            .players
            .as_mut()
            .unwrap()
            .execute_batch("DROP TABLE arena_mode_stats")
            .unwrap();
        let input = arena::parse_cohort(&[json!(1), json!("overall")]).unwrap();
        assert!(arena::cohort(databases.arena().unwrap(), &input).is_err());
    }
}
