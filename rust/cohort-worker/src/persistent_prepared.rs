//! Exact, bounded reuse of the broad persistent fallback (not matched cohorts).
//! Reuse only within an unchanged SQLite read snapshot and the same active
//! cutoff membership. The owner is looked up with identical eligibility and
//! removed before producing the normal sorted result.
use super::{
    Bounds, Input, MAX_VECTOR_BYTES, MEMORY_LIMIT_ERROR, METRICS, Mode, Population, VectorBudget,
    eligibility, projection,
};
use rusqlite::{Connection, params_from_iter};

const MIB: usize = 1024 * 1024;
// Independent regular, PvE-all, PvE-recent slots. Sum <= 32 MiB retained.
const LIMITS: [usize; 3] = [16 * MIB, 8 * MIB, 8 * MIB];

fn cutoff_applies(input: &Input) -> bool {
    input.mode == Mode::Regular || input.recent
}

#[derive(Clone, Copy)]
struct Estimate {
    rows: usize,
    metrics: [usize; 7],
}
impl Estimate {
    fn from_population(p: &Population) -> Self {
        // The old query excludes the target. Leave one extra slot for it.
        Self {
            rows: p.n.saturating_add(1),
            metrics: std::array::from_fn(|i| p.values[i].len().saturating_add(1)),
        }
    }
    fn bytes(self) -> usize {
        self.metrics
            .iter()
            .fold(self.rows.saturating_mul(2), |sum, n| sum.saturating_add(*n))
            .saturating_mul(size_of::<f64>())
    }
}

fn reserve<T>(values: &mut Vec<T>, count: usize, budget: &mut VectorBudget) -> Result<(), String> {
    let bytes = count
        .checked_mul(size_of::<T>())
        .ok_or("prepared size overflow")?;
    if bytes > budget.limit.saturating_sub(budget.used) {
        return Err("prepared population exceeds budget".into());
    }
    values
        .try_reserve_exact(count)
        .map_err(|_| "prepared population allocation failed")?;
    budget.used = budget
        .used
        .checked_add(values.capacity().saturating_mul(size_of::<T>()))
        .filter(|used| *used <= budget.limit)
        .ok_or("prepared population exceeds budget")?;
    Ok(())
}

struct Peer {
    hours: f64,
    raids: f64,
    metrics: [Option<f64>; 7],
}
fn peer(row: &rusqlite::Row<'_>) -> rusqlite::Result<Peer> {
    let mut metrics = [None; 7];
    for (i, value) in metrics.iter_mut().enumerate() {
        *value = row
            .get::<_, Option<f64>>(i + 2)?
            .filter(|v| !(i == 4 && *v <= 0.0));
    }
    Ok(Peer {
        hours: row.get(0)?,
        raids: row.get(1)?,
        metrics,
    })
}

struct Prepared {
    hours: Vec<f64>,
    raids: Vec<f64>,
    metrics: [Vec<f64>; 7],
    cutoff: Option<i64>,
    first_expiry: Option<f64>,
}
impl Prepared {
    fn capacity_bytes(&self) -> usize {
        (self.hours.capacity()
            + self.raids.capacity()
            + self.metrics.iter().map(Vec::capacity).sum::<usize>())
            * size_of::<f64>()
    }
    fn read(
        db: &Connection,
        input: &Input,
        cutoff: i64,
        estimate: Estimate,
        limit: usize,
    ) -> Result<Self, String> {
        let (table, index) = input.mode.source();
        let (where_sql, args) = eligibility(input, cutoff);
        // Retain NULL-aid exclusion, including on legacy imported schemas.
        // Keep ?1 bound for the identical numbered parameter layout.
        let all = where_sql.replace("aid != ?1", "aid IS NOT NULL AND ?1 IS NOT NULL");
        let mut query = db
            .prepare_cached(&format!(
                "SELECT {},profile_updated_at FROM {table} INDEXED BY {index} WHERE {all}",
                projection(input.mode)
            ))
            .map_err(|e| e.to_string())?;
        let mut rows = query
            .query(params_from_iter(args))
            .map_err(|e| e.to_string())?;
        let mut data = Self {
            hours: Vec::new(),
            raids: Vec::new(),
            metrics: std::array::from_fn(|_| Vec::new()),
            cutoff: cutoff_applies(input).then_some(cutoff),
            first_expiry: None,
        };
        let mut budget = VectorBudget { used: 0, limit };
        reserve(&mut data.hours, estimate.rows, &mut budget)?;
        reserve(&mut data.raids, estimate.rows, &mut budget)?;
        for (values, n) in data.metrics.iter_mut().zip(estimate.metrics) {
            reserve(values, n, &mut budget)?;
        }
        while let Some(row) = rows.next().map_err(|e| e.to_string())? {
            let item = peer(row).map_err(|e| e.to_string())?;
            // The normal SQL path remains authoritative for malformed or
            // exceptional numeric values (including nonfinite axis bounds).
            if !item.hours.is_finite()
                || !item.raids.is_finite()
                || item.metrics.iter().flatten().any(|v| !v.is_finite())
            {
                return Err("unsupported prepared peer".into());
            }
            budget.push_item(&mut data.hours, item.hours)?;
            budget.push_item(&mut data.raids, item.raids)?;
            for (values, value) in data.metrics.iter_mut().zip(item.metrics) {
                if let Some(value) = value {
                    budget.push_item(values, value)?;
                }
            }
            if data.cutoff.is_some() {
                let updated = row.get::<_, f64>(9).map_err(|e| e.to_string())?;
                if !updated.is_finite() {
                    return Err("unsupported prepared cutoff".into());
                }
                data.first_expiry = Some(data.first_expiry.map_or(updated, |old| old.min(updated)));
            }
        }
        data.hours.sort_unstable_by(f64::total_cmp);
        data.raids.sort_unstable_by(f64::total_cmp);
        for values in &mut data.metrics {
            values.sort_unstable_by(f64::total_cmp);
        }
        Ok(data)
    }
    fn valid_for(&self, cutoff: i64) -> bool {
        self.cutoff.is_none_or(|built| {
            cutoff >= built
                && self
                    .first_expiry
                    .is_none_or(|expiry| cutoff as f64 <= expiry)
        })
    }
    fn target(db: &Connection, input: &Input, cutoff: i64) -> Result<Option<Peer>, String> {
        let (table, _) = input.mode.source();
        let (where_sql, args) = eligibility(input, cutoff);
        let target = where_sql.replace("aid != ?1", "aid = ?1");
        let mut query = db
            .prepare_cached(&format!(
                "SELECT {} FROM {table} WHERE {target} LIMIT 2",
                projection(input.mode)
            ))
            .map_err(|e| e.to_string())?;
        let mut rows = query
            .query(params_from_iter(args))
            .map_err(|e| e.to_string())?;
        let value = rows
            .next()
            .map_err(|e| e.to_string())?
            .map(peer)
            .transpose()
            .map_err(|e| e.to_string())?;
        if rows.next().map_err(|e| e.to_string())?.is_some() {
            // Imported non-unique identities require the old SQL exclusion.
            return Err("duplicate prepared target".into());
        }
        Ok(value)
    }
    fn removed(sorted: &[f64], value: Option<f64>) -> Result<Option<usize>, String> {
        value
            .map(|v| {
                sorted
                    .binary_search_by(|n| n.total_cmp(&v))
                    .map_err(|_| "prepared target missing from population".into())
            })
            .transpose()
    }
    fn axis(sorted: &[f64], value: Option<f64>) -> Result<Option<Bounds>, String> {
        let remove = Self::removed(sorted, value)?;
        let n = sorted
            .len()
            .checked_sub(usize::from(remove.is_some()))
            .ok_or("empty prepared axis")?;
        if n == 0 {
            return Ok(None);
        }
        let first = usize::from(remove == Some(0));
        let last = sorted.len() - 1 - usize::from(remove == Some(sorted.len() - 1));
        Ok(Some(Bounds {
            min: sorted[first],
            max: sorted[last],
        }))
    }
    fn without(
        sorted: &[f64],
        value: Option<f64>,
        budget: &mut VectorBudget,
    ) -> Result<Vec<f64>, String> {
        let remove = Self::removed(sorted, value)?;
        let mut values = Vec::new();
        reserve(
            &mut values,
            sorted.len() - usize::from(remove.is_some()),
            budget,
        )?;
        if let Some(i) = remove {
            values.extend_from_slice(&sorted[..i]);
            values.extend_from_slice(&sorted[i + 1..]);
        } else {
            values.extend_from_slice(sorted);
        }
        Ok(values)
    }
    fn population(
        &self,
        db: &Connection,
        input: &Input,
        cutoff: i64,
        limit: usize,
    ) -> Result<Population, String> {
        let target = Self::target(db, input, cutoff)?;
        let mut population = Population::empty();
        let mut budget = VectorBudget { used: 0, limit };
        population.n = self
            .hours
            .len()
            .checked_sub(usize::from(target.is_some()))
            .ok_or("prepared target count mismatch")?;
        population.hours = Self::axis(&self.hours, target.as_ref().map(|p| p.hours))?;
        population.raids = Self::axis(&self.raids, target.as_ref().map(|p| p.raids))?;
        for i in 0..METRICS.len() {
            population.values[i] = Self::without(
                &self.metrics[i],
                target.as_ref().and_then(|p| p.metrics[i]),
                &mut budget,
            )?;
        }
        population.sorted = true;
        Ok(population)
    }
}

#[derive(Default)]
struct Slot {
    snapshot: Option<(i64, u64)>,
    stable: usize,
    attempted: bool,
    estimate: Option<Estimate>,
    rejected: Option<usize>,
    prepared: Option<Prepared>,
}
impl Slot {
    fn read(
        &mut self,
        db: &Connection,
        input: &Input,
        cutoff: i64,
        limit: usize,
        other_held: usize,
    ) -> Option<Population> {
        let version: i64 = match db.pragma_query_value(None, "data_version", |row| row.get(0)) {
            Ok(v) => v,
            Err(_) => {
                *self = Self::default();
                return None;
            }
        };
        let snapshot = (version, db.total_changes());
        if self.snapshot != Some(snapshot)
            || self.prepared.as_ref().is_some_and(|p| !p.valid_for(cutoff))
        {
            self.snapshot = Some(snapshot);
            self.stable = 1;
            self.attempted = false;
            self.estimate = None;
            self.prepared = None;
            return None;
        }
        self.stable = self.stable.saturating_add(1);
        // Reserve based on an already completed cold scan; no repeated build
        // under short write-churn or known memory-budget failures.
        let threshold = if input.median { 4 } else { 3 };
        if !self.attempted
            && self.stable >= threshold
            && let Some(hint) = self.estimate
            && hint.bytes() <= limit
            && self
                .rejected
                .is_none_or(|b| hint.bytes().saturating_add(MIB) <= b)
        {
            self.attempted = true;
            match Prepared::read(db, input, cutoff, hint, limit) {
                Ok(p) => {
                    self.prepared = Some(p);
                    self.rejected = None;
                }
                // Persistent hysteresis is only for a proven size failure.
                // Invalid data, I/O or transient allocation failures may be
                // fixed by the very next snapshot without any size change.
                Err(error)
                    if error == MEMORY_LIMIT_ERROR
                        || error == "prepared population exceeds budget" =>
                {
                    self.rejected = Some(hint.bytes())
                }
                Err(_) => self.rejected = None,
            }
        }
        self.prepared.as_ref().and_then(|p| {
            p.population(
                db,
                input,
                cutoff,
                MAX_VECTOR_BYTES - other_held - p.capacity_bytes(),
            )
            .ok()
        })
    }
}

#[derive(Default)]
pub(super) struct Cache {
    slots: [Slot; 3],
}
impl Cache {
    pub(super) fn capacity_bytes(&self) -> usize {
        self.slots
            .iter()
            .filter_map(|s| s.prepared.as_ref())
            .map(Prepared::capacity_bytes)
            .sum()
    }
    pub(super) fn clear(&mut self) {
        *self = Self::default();
    }
    pub(super) fn before_job(&mut self, kind: &str) {
        if !matches!(
            kind,
            "persistent"
                | "persistent_snapshot"
                | "stored_pvp_snapshot_v2"
                | "nickname_index"
                | "nickname_index_batch"
                | "seasonal_achievement_baseline"
                | "native_worker_contract"
        ) {
            self.clear();
        }
    }
    fn index(input: &Input) -> usize {
        if input.mode == Mode::Regular {
            0
        } else if input.recent {
            2
        } else {
            1
        }
    }
    pub(super) fn read(
        &mut self,
        db: &Connection,
        input: &Input,
        cutoff: i64,
    ) -> Option<Population> {
        let i = Self::index(input);
        let other_held = self.capacity_bytes()
            - self.slots[i]
                .prepared
                .as_ref()
                .map_or(0, Prepared::capacity_bytes);
        self.slots[i].read(db, input, cutoff, LIMITS[i], other_held)
    }
    pub(super) fn observe(&mut self, input: &Input, population: &Population) {
        self.slots[Self::index(input)].estimate = Some(Estimate::from_population(population));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Job, compute_at, read_population, result};
    use serde_json::json;
    fn db() -> Connection {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch("CREATE TABLE players(aid INTEGER PRIMARY KEY,hours REAL,pmc_raids REAL,pvp_stats_known INTEGER,profile_updated_at INTEGER,kd_ratio REAL,pmc_kd_ratio REAL,kills_per_raid REAL,pmc_survival_rate REAL,longest_win_streak INTEGER,level INTEGER,pvp_stats_version INTEGER,pmc_killed_pmc INTEGER);
           CREATE TABLE mode_players(mode TEXT,aid INTEGER,hours REAL,pmc_raids REAL,pvp_stats_known INTEGER,profile_updated_at INTEGER,kd_ratio REAL,pmc_kd_ratio REAL,kills_per_raid REAL,pmc_survival_rate REAL,longest_win_streak INTEGER,level INTEGER,pvp_stats_version INTEGER,pmc_killed_pmc INTEGER,PRIMARY KEY(mode,aid));
           CREATE TABLE excluded_players(aid INTEGER PRIMARY KEY);
           CREATE INDEX idx_players_cohort ON players(hours,pmc_raids,pvp_stats_known,profile_updated_at,aid,kd_ratio,pmc_kd_ratio,kills_per_raid,pmc_survival_rate,longest_win_streak,level,pvp_stats_version,pmc_killed_pmc);
           CREATE INDEX idx_mode_players_cohort ON mode_players(mode,hours,pmc_raids,pvp_stats_known,profile_updated_at,aid,kd_ratio,pmc_kd_ratio,kills_per_raid,pmc_survival_rate,longest_win_streak,level,pvp_stats_version,pmc_killed_pmc);
           WITH RECURSIVE ids(aid) AS (VALUES(1) UNION ALL SELECT aid+1 FROM ids WHERE aid<80)
           INSERT INTO players SELECT aid,100+aid,20+aid,aid%3!=0,100+aid,aid%7,aid%11,CASE aid%5 WHEN 0 THEN NULL ELSE aid%17 END,aid%100,aid%13,aid%79,aid%2,aid%5 FROM ids;
           INSERT INTO mode_players SELECT 'pve',* FROM players;
           INSERT INTO excluded_players VALUES (2),(9);").unwrap();
        db
    }
    fn input(mode: &str, recent: bool, median: bool, aid: i64) -> Input {
        Input::parse(&Job{kind:"persistent".into(),mode:mode.into(),args:vec![json!(1e8),json!(1e8),json!(aid),json!("hours"),json!(if median{"median"}else{"trimmed_mean"}),json!(if recent{"90d"}else{"all"}),json!({"kd_ratio":2.5,"pmc_kd_ratio":1,"kills_per_raid":3,"killed_pmc_per_raid":0.5,"pmc_survival_rate":50,"longest_win_streak":4,"level":25})]}).unwrap()
    }
    #[test]
    fn prepared_fallback_matches_legacy_and_invalidates_cutoff_and_writes() {
        let mut db = db();
        let mut cache = Cache::default();
        for (mode, recent) in [("regular", false), ("pve", false), ("pve", true)] {
            for i in 0..12 {
                let input = input(
                    mode,
                    recent,
                    i % 2 == 1,
                    [1, 2, 3, 7, 9, 50, 80, 900][i % 8],
                );
                let expected = compute_at(&mut db, &input, 100, None).unwrap();
                assert_eq!(
                    compute_at(&mut db, &input, 100, Some(&mut cache)).unwrap(),
                    expected
                );
            }
        }
        assert!(cache.slots.iter().all(|s| s.prepared.is_some()));
        // A cutoff crossing the earliest active peer, and a rollback, must
        // not reuse previously prepared eligibility.
        for cutoff in [145, 90] {
            let q = input("regular", false, false, 1);
            let expected = compute_at(&mut db, &q, cutoff, None).unwrap();
            assert_eq!(
                compute_at(&mut db, &q, cutoff, Some(&mut cache)).unwrap(),
                expected
            );
            assert!(cache.slots[0].prepared.is_none());
        }
        db.execute("INSERT INTO excluded_players VALUES (7)", [])
            .unwrap();
        let q = input("pve", false, false, 1);
        let expected = compute_at(&mut db, &q, 100, None).unwrap();
        assert_eq!(
            compute_at(&mut db, &q, 100, Some(&mut cache)).unwrap(),
            expected
        );
        assert!(cache.slots[1].prepared.is_none());
    }
    #[test]
    fn prepared_population_reads_pinned_wal_and_invalidates_external_commit() {
        let dir = std::env::temp_dir().join(format!(
            "persistent-prepared-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir(&dir).unwrap();
        let path = dir.join("players.db");
        {
            let fixture = db();
            fixture
                .execute("VACUUM INTO ?1", [path.to_str().unwrap()])
                .unwrap();
            let writer = Connection::open(&path).unwrap();
            writer.execute_batch("PRAGMA journal_mode=WAL").unwrap();
            let mut reader =
                Connection::open_with_flags(&path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
                    .unwrap();
            let mut cache = Cache::default();
            let q = input("regular", false, false, 1);
            let expected = compute_at(&mut reader, &q, 100, None).unwrap();
            for _ in 0..4 {
                assert_eq!(
                    compute_at(&mut reader, &q, 100, Some(&mut cache)).unwrap(),
                    expected
                );
            }
            assert!(cache.slots[0].prepared.is_some());
            let tx = reader.transaction().unwrap();
            let legacy = read_population(&tx, &q, 100, None).unwrap();
            writer
                .execute("UPDATE players SET kd_ratio=99", [])
                .unwrap();
            writer
                .execute("INSERT INTO excluded_players VALUES (7)", [])
                .unwrap();
            let cached = cache.read(&tx, &q, 100).unwrap();
            assert_eq!(
                result(&q, 30, cached, "population", None),
                result(&q, 30, legacy, "population", None)
            );
            tx.commit().unwrap();
            let fresh = compute_at(&mut reader, &q, 100, None).unwrap();
            assert_ne!(fresh, expected);
            assert_eq!(
                compute_at(&mut reader, &q, 100, Some(&mut cache)).unwrap(),
                fresh
            );
            assert!(cache.slots[0].prepared.is_none());
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn preflight_budget_and_duplicate_legacy_owner_fall_back() {
        let mut db = db();
        db.execute_batch("ALTER TABLE mode_players RENAME TO original; DROP INDEX idx_mode_players_cohort;
           CREATE TABLE mode_players AS SELECT * FROM original UNION ALL SELECT * FROM original WHERE aid=3;
           CREATE INDEX idx_mode_players_cohort ON mode_players(mode,hours,pmc_raids,pvp_stats_known,profile_updated_at,aid,kd_ratio,pmc_kd_ratio,kills_per_raid,pmc_survival_rate,longest_win_streak,level,pvp_stats_version,pmc_killed_pmc);").unwrap();
        let q = input("pve", false, false, 3);
        let before = read_population(&db, &q, 100, None).unwrap();
        let hint = Estimate::from_population(&before);
        assert!(Prepared::read(&db, &q, 100, hint, 16).is_err());
        let prepared = Prepared::read(&db, &q, 100, hint, LIMITS[1]).unwrap();
        assert!(prepared.population(&db, &q, 100, MAX_VECTOR_BYTES).is_err());
        let mut cache = Cache::default();
        let expected = compute_at(&mut db, &q, 100, None).unwrap();
        for _ in 0..5 {
            assert_eq!(
                compute_at(&mut db, &q, 100, Some(&mut cache)).unwrap(),
                expected
            );
        }
    }

    #[test]
    fn repaired_same_size_snapshot_can_prepare_and_pressure_releases_all_capacity() {
        let mut db = db();
        let mut cache = Cache::default();
        let q = input("regular", false, false, 1);
        // Timestamp is only needed by the prepared cutoff tracking, not by
        // legacy metric materialization. A malformed timestamp is recoverable.
        db.execute(
            "UPDATE players SET profile_updated_at=1e999 WHERE aid=4",
            [],
        )
        .unwrap();
        for _ in 0..5 {
            compute_at(&mut db, &q, 100, Some(&mut cache)).unwrap();
        }
        assert!(cache.slots[0].prepared.is_none());
        assert!(cache.slots[0].rejected.is_none());
        db.execute("UPDATE players SET profile_updated_at=104 WHERE aid=4", [])
            .unwrap();
        for (mode, recent) in [("regular", false), ("pve", false), ("pve", true)] {
            let q = input(mode, recent, false, 1);
            for _ in 0..4 {
                assert_eq!(
                    compute_at(&mut db, &q, 100, Some(&mut cache)).unwrap(),
                    compute_at(&mut db, &q, 100, None).unwrap()
                );
            }
        }
        assert!(cache.slots.iter().all(|slot| slot.prepared.is_some()));
        let held = cache.capacity_bytes();
        assert!(held > 0);
        assert!(held <= LIMITS.iter().sum());
        cache.before_job("stored_pvp_snapshot_v2");
        assert_eq!(cache.capacity_bytes(), held);
        let expected = read_population(&db, &q, 100, None).unwrap();
        let actual = super::super::read_with_cache_budget_limit(
            &db,
            &q,
            100,
            None,
            Some(&mut cache),
            held + 8,
        )
        .unwrap();
        assert_eq!(
            result(&q, 30, actual, "population", None),
            result(&q, 30, expected, "population", None)
        );
        assert_eq!(cache.capacity_bytes(), 0);
        for _ in 0..4 {
            compute_at(&mut db, &q, 100, Some(&mut cache)).unwrap();
        }
        assert!(cache.capacity_bytes() > 0);
        cache.before_job("seasonal_average");
        assert_eq!(cache.capacity_bytes(), 0);
    }
}
