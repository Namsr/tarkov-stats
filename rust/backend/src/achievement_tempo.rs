//! Shared computation for the native publisher and read-only admin report.
mod report;
use crate::{
    config::{self, Config},
    progression_timeline::stats_json,
};
use chrono::DateTime;
pub(crate) use report::router as admin_router;
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    env,
    error::Error,
    path::PathBuf,
    time::{Duration, Instant},
};

type Result<T> = std::result::Result<T, Box<dyn Error>>;
const TTL_MS: i64 = 86_400_000;
const MIN_SAMPLE: usize = 100;
const P1_SAMPLE: usize = 500;
const IDS: [&str; 10] = [
    "6512f1e3be73cc7f07358ed5",
    "65140ab8ec10ff011f17cc10",
    "6514143d59647d2cb3213c93",
    "65141c80ec10ff011f17cc3e",
    "676091c0f457869a94017a23",
    "676094451fec2f7426093be6",
    "6842c25bd02bc07d70054019",
    "6842c27a38482d35ac0bd847",
    "68d3fe84757f8967ec09099b",
    "68d3ff840531ed76e808866c",
];
const KEYS: [&str; 9] = [
    "killa15",
    "ultra15",
    "ultra1",
    "prestige1",
    "prestige2",
    "prestige3",
    "prestige4",
    "prestige5",
    "prestige6",
];

#[derive(Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
struct Scope {
    mode: String,
    cycle_id: String,
    starts_at: i64,
    ends_at: Option<i64>,
}
#[derive(Default, Serialize, Deserialize)]
struct Unlocks {
    times: BTreeMap<String, f64>,
    invalid: Vec<String>,
    malformed: bool,
}
#[derive(Serialize, Deserialize)]
struct Cohort {
    key: String,
    values: Vec<(f64, i64)>,
    omitted: BTreeMap<String, usize>,
}
struct Measurement {
    from_at: Option<f64>,
    to_at: Option<f64>,
    elapsed: std::result::Result<f64, &'static str>,
}
fn epoch(s: &str) -> f64 {
    DateTime::parse_from_rfc3339(s).unwrap().timestamp_millis() as f64
}
fn add(out: &mut Unlocks, id: &str, value: &Value, now: f64) {
    if !IDS.contains(&id) || value.is_null() {
        return;
    }
    let n = value
        .as_f64()
        .or_else(|| {
            value.as_str().and_then(|raw| {
                let s = config::trim(raw);
                if s.starts_with("0x") || s.starts_with("0X") {
                    u64::from_str_radix(&s[2..], 16).ok().map(|n| n as f64)
                } else if s.starts_with("0o") || s.starts_with("0O") {
                    u64::from_str_radix(&s[2..], 8).ok().map(|n| n as f64)
                } else if s.starts_with("0b") || s.starts_with("0B") {
                    u64::from_str_radix(&s[2..], 2).ok().map(|n| n as f64)
                } else {
                    s.parse::<f64>().ok()
                }
            })
        })
        .map(|n| if n < 1e12 { n * 1000.0 } else { n });
    if let Some(at) = n.filter(|n| {
        (1577836800000.0..=now).contains(n) && out.times.get(id).is_none_or(|old| old == n)
    }) {
        out.times.insert(id.to_owned(), at);
    } else if !out.invalid.iter().any(|key| key == id) {
        out.invalid.push(id.to_owned());
    }
}
fn parse(raw: &str, achievements: Option<&str>, now: i64) -> Result<Unlocks> {
    let mut out = Unlocks::default();
    let parsed = serde_json::from_str::<Value>(raw);
    let stats = if parsed.as_ref().is_ok_and(Value::is_object) {
        Some(stats_json::decode(raw).ok_or("tempo_invalid_storage_envelope")?)
    } else {
        None
    };
    if let Some(stats) = stats {
        match stats.get("achievementUnlocks") {
            None | Some(Value::Null) => (),
            Some(Value::Object(map)) => {
                for (id, value) in map {
                    add(&mut out, id, value, now as f64);
                }
            }
            _ => out.malformed = true,
        }
    } else {
        out.malformed = true;
    }
    if parsed.is_ok() {
        match serde_json::from_str::<Value>(achievements.unwrap_or("[]")) {
            Ok(Value::Object(map)) => {
                for (id, value) in map {
                    add(&mut out, &id, &value, now as f64);
                }
            }
            Ok(Value::Array(rows)) => {
                for row in rows {
                    if let Some(id) = row["id"].as_str() {
                        add(&mut out, id, &row["unlockedAt"], now as f64);
                    }
                }
            }
            _ => out.malformed = true,
        }
    }
    for id in &out.invalid {
        out.times.remove(id);
    }
    Ok(out)
}

struct Model {
    regular: f64,
    prestige: f64,
    events: [(f64, f64); 3],
}
impl Default for Model {
    fn default() -> Self {
        Self {
            regular: epoch("2025-11-15T00:00:00+03:00"),
            prestige: epoch("2026-05-08T00:00:00+03:00"),
            events: [
                (
                    epoch("2024-08-14T00:00:00+03:00"),
                    epoch("2024-08-20T00:00:00+03:00"),
                ),
                (
                    epoch("2024-11-29T00:00:00+03:00"),
                    epoch("2024-12-06T00:00:00+03:00"),
                ),
                (
                    epoch("2025-05-31T00:00:00+03:00"),
                    epoch("2025-06-08T00:00:00+03:00"),
                ),
            ],
        }
    }
}
impl Model {
    fn measurements(&self, unlock: &Unlocks, scope: &Scope) -> [Measurement; KEYS.len()] {
        let time = |i: usize| unlock.times.get(IDS[i]).copied();
        let broken = |lo, hi| {
            (lo..hi).any(|i| (i + 1..hi).any(|j| time(i).zip(time(j)).is_some_and(|(a, b)| a >= b)))
        };
        let (broken_killa, broken_prestige) = (broken(0, 3), broken(4, 10));
        std::array::from_fn(|i| {
            let (a, b) = match i {
                0 => (0, 1),
                1 => (1, 2),
                2 => (0, 2),
                _ => (i, i + 1),
            };
            let (from_at, to_at) = (time(a), time(b));
            let elapsed = if unlock.malformed {
                "invalid_profile"
            } else if scope.mode == "seasonal" && a >= 3 {
                "seasonal_prestige_unverified"
            } else if unlock.invalid.iter().any(|id| id == IDS[a] || id == IDS[b]) {
                "invalid_dates"
            } else if let Some((from, to)) = from_at.zip(to_at) {
                let start = if scope.mode == "regular" {
                    if (3..7).contains(&a) {
                        self.prestige
                    } else {
                        self.regular
                    }
                } else {
                    scope.starts_at as f64
                };
                if from > to {
                    "reversed_dates"
                } else if from == to {
                    "equal_dates"
                } else if (a >= 3 && broken_prestige) || (a < 3 && broken_killa) {
                    "invalid_dates"
                } else if from < start || scope.ends_at.is_some_and(|end| to >= end as f64) {
                    "outside_period"
                } else if a < 3
                    && self
                        .events
                        .iter()
                        .any(|(start, end)| from < *end && to >= *start)
                {
                    "event_overlap"
                } else {
                    return Measurement {
                        from_at,
                        to_at,
                        elapsed: Ok((to - from) / TTL_MS as f64),
                    };
                }
            } else {
                "missing_dates"
            };
            Measurement {
                from_at,
                to_at,
                elapsed: Err(elapsed),
            }
        })
    }
}
fn summary(c: &Cohort) -> Value {
    let n = c.values.len();
    let q = |p: f64| {
        c.values
            .get(((n as f64 * p).ceil() as usize).saturating_sub(1))
            .map(|r| r.0)
    };
    json!({"key":c.key,"n":n,"median":q(0.5),"p5":q(0.05),"p1":if n>=P1_SAMPLE{q(0.01)}else{None},
  "examples":if n>=MIN_SAMPLE{c.values.iter().take(5).map(|r|r.1).collect::<Vec<_>>()}else{vec![]},"omitted":c.omitted})
}
const SCHEMA: &str = "CREATE TABLE IF NOT EXISTS achievement_tempo_profiles (
  mode TEXT NOT NULL, cycle_id TEXT NOT NULL, aid INTEGER NOT NULL,
  revision INTEGER NOT NULL, observed_at INTEGER NOT NULL, unlocks_json TEXT NOT NULL,
  PRIMARY KEY(mode, cycle_id, aid)
);
CREATE TABLE IF NOT EXISTS achievement_tempo_publications (
  mode TEXT NOT NULL, cycle_id TEXT NOT NULL, payload TEXT NOT NULL,
  PRIMARY KEY(mode, cycle_id)
);";
fn initialize(source: &mut Connection) -> Result<()> {
    let tx = source.transaction_with_behavior(TransactionBehavior::Immediate)?;
    tx.execute_batch("CREATE TABLE IF NOT EXISTS achievement_tempo_exclusions (id INTEGER PRIMARY KEY CHECK(id=1), seed TEXT NOT NULL, revision INTEGER NOT NULL);
  CREATE INDEX IF NOT EXISTS idx_tempo_confirmed_bans ON player_profiles(aid) WHERE confirmed_banned != 0;
  INSERT OR IGNORE INTO achievement_tempo_exclusions VALUES (1, lower(hex(randomblob(16))), 0);")?;
    let mut repaired = false;
    for (event, check) in [
        ("insert", "NEW.confirmed_banned != 0"),
        (
            "update",
            "OLD.confirmed_banned IS NOT NEW.confirmed_banned OR (OLD.aid IS NOT NEW.aid AND (OLD.confirmed_banned != 0 OR NEW.confirmed_banned != 0))",
        ),
        ("delete", "OLD.confirmed_banned != 0"),
    ] {
        let upper = event.to_uppercase();
        for (prefix, table, when) in [
            ("exclusions", "excluded_players", String::new()),
            ("bans", "player_profiles", format!(" WHEN {check}")),
        ] {
            let name = format!("tempo_{prefix}_{event}");
            let ddl = format!(
                "CREATE TRIGGER {name} AFTER {upper} ON {table}{when} BEGIN UPDATE achievement_tempo_exclusions SET revision = revision + 1 WHERE id = 1; END"
            );
            let old = tx
                .query_row(
                    "SELECT sql FROM sqlite_master WHERE type='trigger' AND name=?",
                    [&name],
                    |r| r.get::<_, String>(0),
                )
                .optional()?;
            if let Some(old) = old {
                if old
                    .trim()
                    .trim_end_matches(';')
                    .split_whitespace()
                    .eq(ddl.split_whitespace())
                {
                    continue;
                }
                tx.execute_batch(&format!("DROP TRIGGER {name};"))?;
            }
            tx.execute_batch(&ddl)?;
            repaired = true;
        }
    }
    if repaired {
        tx.execute(
            "UPDATE achievement_tempo_exclusions SET revision=revision+1 WHERE id=1",
            [],
        )?;
    }
    tx.commit()?;
    Ok(())
}
fn materialize(
    source: &mut Connection,
    output: &mut Connection,
    scope: &Scope,
    now: i64,
    deadline: Instant,
) -> Result<Value> {
    let check = || {
        if Instant::now() >= deadline {
            Err("tempo_deadline")
        } else {
            Ok(())
        }
    };
    let src = source.transaction()?;
    let (seed, revision): (String, i64) = src.query_row(
        "SELECT seed,revision FROM achievement_tempo_exclusions WHERE id=1",
        [],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    let exclusions = format!("{seed}:{revision}");
    let out = output.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let identity = params![scope.mode, scope.cycle_id];
    // Extract only the previous generation header, not its large cohort arrays.
    let previous=out.query_row("SELECT json_extract(payload,'$.version'), json_extract(payload,'$.scope'), json_extract(payload,'$.exclusions') FROM achievement_tempo_publications WHERE mode=? AND cycle_id=?",identity,
 |r|Ok((r.get::<_,i64>(0)?,r.get::<_,String>(1)?,r.get::<_,String>(2)?))).optional()?;
    let same = if let Some((v, s, e)) = previous {
        v == 2 && serde_json::from_str::<Scope>(&s)? == *scope && e.split(':').next() == Some(&seed)
    } else {
        false
    };
    if !same {
        out.execute(
            "DELETE FROM achievement_tempo_profiles WHERE mode=? AND cycle_id=?",
            identity,
        )?;
    }
    let mut profiles = 0;
    let mut decoded = 0;
    let mut cohorts = KEYS.map(|key| Cohort {
        key: key.to_owned(),
        values: vec![],
        omitted: BTreeMap::new(),
    });
    let model = Model::default();
    {
        let mut identities = src.prepare(
            "SELECT p.aid,
   EXISTS(SELECT 1 FROM player_profiles b WHERE b.aid=p.aid AND b.confirmed_banned != 0),
   COALESCE(r.revision,0), EXISTS(SELECT 1 FROM excluded_players e WHERE e.aid=p.aid)
   FROM player_profiles p LEFT JOIN progression_personal_revisions r
   ON (r.mode,r.cycle_id,r.aid)=(p.mode,p.cycle_id,p.aid)
   WHERE p.mode=? AND p.cycle_id=? ORDER BY p.aid",
        )?;
        let mut rows = identities.query(identity)?;
        let mut cached=out.prepare("SELECT unlocks_json FROM achievement_tempo_profiles WHERE mode=? AND cycle_id=? AND aid=? AND revision=?")?;
        let mut latest=src.prepare("SELECT profile_updated_at, stats_json, achievements FROM progression_snapshots WHERE mode=? AND cycle_id=? AND aid=? ORDER BY profile_updated_at DESC,id DESC LIMIT 1")?;
        let mut save=out.prepare("INSERT INTO achievement_tempo_profiles VALUES (?,?,?,?,?,?) ON CONFLICT(mode,cycle_id,aid) DO UPDATE SET revision=excluded.revision,observed_at=excluded.observed_at,unlocks_json=excluded.unlocks_json")?;
        while let Some(row) = rows.next()? {
            check()?;
            let (aid, banned, rev, excluded): (i64, bool, i64, bool) =
                (row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?);
            let cache = if rev != 0 && same {
                cached
                    .query_row(params![scope.mode, scope.cycle_id, aid, rev], |r| {
                        r.get::<_, String>(0)
                    })
                    .optional()?
            } else {
                None
            };
            let unlock = if let Some(cache) = cache {
                serde_json::from_str(&cache)?
            } else {
                let mut rows = latest.query(params![scope.mode, scope.cycle_id, aid])?;
                let Some(row) = rows.next()? else {
                    continue;
                };
                let observed: i64 = row.get(0)?;
                let raw = row.get_ref(1)?.as_str()?;
                let achievements = row.get_ref(2)?.as_str_or_null()?;
                if raw.len() > 12 * 1024 * 1024
                    || achievements.is_some_and(|s| s.len() > 1024 * 1024)
                {
                    return Err("tempo_storage_budget".into());
                }
                let unlock = parse(raw, achievements, now.min(observed))?;
                save.execute(params![
                    scope.mode,
                    scope.cycle_id,
                    aid,
                    rev,
                    observed,
                    serde_json::to_string(&unlock)?
                ])?;
                decoded += 1;
                unlock
            };
            if banned || excluded {
                continue;
            }
            profiles += 1;
            for (cohort, measurement) in cohorts.iter_mut().zip(model.measurements(&unlock, scope))
            {
                match measurement.elapsed {
                    Ok(days) => cohort.values.push((days, aid)),
                    Err(reason) => {
                        if let Some(count) = cohort.omitted.get_mut(reason) {
                            *count += 1;
                        } else {
                            cohort.omitted.insert(reason.to_owned(), 1);
                        }
                    }
                }
            }
        }
    }
    for c in &mut cohorts {
        check()?;
        c.values
            .sort_unstable_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
    }
    #[derive(Serialize)]
    #[serde(rename_all = "camelCase")]
    struct Publication<'a> {
        version: i64,
        scope: &'a Scope,
        exclusions: &'a str,
        generated_at: i64,
        profiles: usize,
        cohorts: &'a [Cohort],
    }
    let publication = serde_json::to_string(&Publication {
        version: 2,
        scope,
        exclusions: &exclusions,
        generated_at: now,
        profiles,
        cohorts: &cohorts,
    })?;
    out.execute("INSERT INTO achievement_tempo_publications VALUES (?,?,?) ON CONFLICT(mode,cycle_id) DO UPDATE SET payload=excluded.payload",params![scope.mode,scope.cycle_id,publication])?;
    check()?;
    out.commit()?;
    Ok(
        json!({"mode":scope.mode,"skipped":false,"decoded":decoded,"profiles":profiles,"cohorts":cohorts.iter().map(summary).collect::<Vec<_>>()}),
    )
}
fn paths() -> (PathBuf, PathBuf) {
    let sp = ["PROGRESSION_SQLITE_PATH", "PROGRESSION_DB_PATH"]
        .iter()
        .find_map(|k| env::var_os(k).filter(|s| !s.is_empty()))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/data/progression.db"));
    let op = env::var_os("ACHIEVEMENT_TEMPO_SQLITE_PATH")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| sp.with_file_name("achievement-tempo.db"));
    (sp, op)
}
fn regular_scope() -> Scope {
    Scope {
        mode: "regular".into(),
        cycle_id: "persistent".into(),
        starts_at: 0,
        ends_at: None,
    }
}
fn seasonal_scope(cfg: &Config) -> Option<Scope> {
    let id = cfg.leaderboard_cycle()?;
    Some(Scope {
        mode: "seasonal".into(),
        cycle_id: id.into(),
        starts_at: cfg.leaderboard_starts(),
        ends_at: env::var("SEASONAL_ENDS_AT")
            .ok()
            .and_then(|s| config::timestamp(&s)),
    })
}
pub fn run() -> Result<bool> {
    let start = Instant::now();
    let (sp, op) = paths();
    if sp == op || (op.exists() && std::fs::canonicalize(&sp)? == std::fs::canonicalize(&op)?) {
        return Err("tempo_output_must_be_separate".into());
    }
    #[cfg(unix)]
    if op.exists() {
        use std::os::unix::fs::MetadataExt;
        let a = std::fs::metadata(&sp)?;
        let b = std::fs::metadata(&op)?;
        if (a.dev(), a.ino()) == (b.dev(), b.ino()) {
            return Err("tempo_output_must_be_separate".into());
        }
    }
    let mut source = Connection::open_with_flags(sp, rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE)?;
    source.busy_timeout(Duration::from_millis(250))?;
    initialize(&mut source)?;
    let mut output = Connection::open(op)?;
    output.busy_timeout(Duration::from_millis(250))?;
    output.execute_batch("PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL;")?;
    output.execute_batch(SCHEMA)?;
    let scopes = std::iter::once(regular_scope()).chain(seasonal_scope(&Config::from_env()));
    let (mut results, mut errors) = (vec![], vec![]);
    for scope in scopes {
        match materialize(
            &mut source,
            &mut output,
            &scope,
            crate::now_ms(),
            start + Duration::from_secs(180),
        ) {
            Ok(result) => results.push(result),
            Err(e) => errors.push(json!({"mode":scope.mode,"error":e.to_string()})),
        }
    }
    println!(
        "{}",
        json!({"event":"achievement_tempo_publication","durationMs":start.elapsed().as_millis(),"results":results,"errors":errors})
    );
    Ok(errors.is_empty())
}

#[cfg(test)]
mod repair_tests {
    use super::*;
    #[test]
    fn repairing_existing_exclusion_trigger_changes_revision_once() {
        let mut db = Connection::open_in_memory().unwrap();
        db.execute_batch(
            "CREATE TABLE player_profiles(aid INTEGER,confirmed_banned INTEGER);
            CREATE TABLE excluded_players(aid INTEGER PRIMARY KEY);",
        )
        .unwrap();
        initialize(&mut db).unwrap();
        let revision = |db: &Connection| {
            db.query_row(
                "SELECT revision FROM achievement_tempo_exclusions WHERE id=1",
                [],
                |r| r.get::<_, i64>(0),
            )
            .unwrap()
        };
        let old = revision(&db);
        db.execute_batch("DROP TRIGGER tempo_exclusions_insert;
            CREATE TRIGGER tempo_exclusions_insert AFTER INSERT ON excluded_players BEGIN SELECT 1; END;
            INSERT INTO excluded_players VALUES (1);").unwrap();
        assert_eq!(revision(&db), old);
        initialize(&mut db).unwrap();
        assert_eq!(revision(&db), old + 1);
        initialize(&mut db).unwrap();
        assert_eq!(revision(&db), old + 1);
        db.execute("INSERT INTO excluded_players VALUES (2)", [])
            .unwrap();
        assert_eq!(revision(&db), old + 2);
    }
}
