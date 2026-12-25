//! Evaluate the complete Seasonal model from one committed profile and
//! population. The optional writer can change only its versioned risk row.
use crate::{
    config::{self, Config},
    nonregular_risk, now_ms, seasonal_reader,
    seasonal_risk_owners::{self, Population},
    tracked_pve_http::configured_path,
};
use rusqlite::{Connection, OpenFlags, TransactionBehavior, params, types::ValueRef};
use serde_json::{Value, json};
use std::{
    path::Path,
    sync::{Arc, Mutex},
    time::Duration,
};

const MAX_SAFE: i64 = 9_007_199_254_740_991;
const DAY: f64 = 86_400_000.0;
const LIMIT: usize = 500_000;
const KEYS: [&str; 5] = [
    "pmc_survival_rate",
    "pmc_kd_ratio",
    "pmc_kills_per_raid",
    "longest_win_streak",
    "prestige",
];
const ELIGIBLE:&str="WITH eligible AS (
    SELECT p.aid,p.lifetime_pvp_hours AS hours,latest.pmc_raids,latest.pmc_survived,latest.pmc_deaths,
        latest.pmc_kills,latest.killed_pmc,latest.longest_win_streak,latest.prestige
    FROM player_profiles p JOIN progression_snapshots latest ON latest.id=(
      SELECT current.id FROM progression_snapshots current WHERE current.mode=p.mode AND current.cycle_id=p.cycle_id
      AND current.aid=p.aid ORDER BY current.profile_updated_at DESC,current.id DESC LIMIT 1)
    WHERE p.mode='seasonal' AND p.cycle_id=?1 AND p.confirmed_banned=0
      AND NOT EXISTS(SELECT 1 FROM excluded_players e WHERE e.aid=p.aid)
      AND p.lifetime_pvp_hours>0 AND latest.pmc_raids>0 AND p.aid!=?2)";
const RANGE: &str = " WHERE hours>=?3 AND hours<=?4 AND pmc_raids>=?5 AND pmc_raids<=?6";

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

#[derive(Default)]
pub(crate) struct OwnerCache {
    entry: Mutex<Option<(CacheKey, Arc<Population>)>>,
}
#[derive(PartialEq, Eq)]
struct CacheKey {
    identity: (u64, u64),
    cycle: String,
    schema: i64,
    revision: i64,
}
type FileIdentity = (u64, u64);
#[cfg(unix)]
fn file_identity(path: &Path) -> Option<FileIdentity> {
    use std::os::unix::fs::MetadataExt;
    if path.to_str()?.starts_with("file:") {
        return None;
    }
    let file = std::fs::metadata(path).ok()?;
    Some((file.dev(), file.ino()))
}
#[cfg(not(unix))]
fn file_identity(_: &Path) -> Option<FileIdentity> {
    None
}

impl CacheKey {
    fn read(
        path: &Path,
        cycle: &str,
        db: &Connection,
        expected: Option<FileIdentity>,
    ) -> Option<Self> {
        #[cfg(not(unix))]
        {
            let _ = (path, cycle, db, expected);
            return None;
        }
        #[cfg(unix)]
        {
            // Pin the identity sampled just before opening. SQLite's moved check
            // also tests its live descriptor; if the path changed, bypass reuse.
            // These bounded checks cover a normal atomic promotion, not arbitrary
            // repeated ABA path changes while a request is executing.
            let file = expected?;
            let opened = Path::new(db.path()?);
            if file_identity(path)? != file || file_identity(opened)? != file {
                return None;
            }
            let mut moved = 1;
            db.file_control(
                rusqlite::DEFAULT_NAME,
                rusqlite::FileControl::HasMoved(&mut moved),
            )
            .ok()?;
            if moved != 0 || file_identity(path)? != file || file_identity(opened)? != file {
                return None;
            }
            let schema = db
                .pragma_query_value(None, "schema_version", |r| r.get(0))
                .ok()?;
            let revision = db
                .query_row(
                    "SELECT revision FROM risk_population_revisions WHERE scope='seasonal'",
                    [],
                    |r| r.get(0),
                )
                .ok()?;
            Some(Self {
                identity: file,
                cycle: cycle.to_owned(),
                schema,
                revision,
            })
        }
    }
}
impl OwnerCache {
    fn get(
        &self,
        db: &Connection,
        path: &Path,
        cycle: &str,
        expected: Option<FileIdentity>,
    ) -> Result<Option<Arc<Population>>> {
        let key = CacheKey::read(path, cycle, db, expected);
        if key.is_none() {
            return seasonal_risk_owners::load(db, cycle)
                .map(|p| p.map(Arc::new))
                .map_err(Into::into);
        }
        let mut entry = self
            .entry
            .lock()
            .map_err(|_| "Seasonal owner cache unavailable")?;
        if let Some((_, rows)) = entry
            .as_ref()
            .filter(|(current, _)| Some(current) == key.as_ref())
        {
            return Ok(Some(rows.clone()));
        }
        let rows = seasonal_risk_owners::load(db, cycle)?.map(Arc::new);
        *entry = key.zip(rows.clone());
        Ok(rows)
    }
}
fn number(v: &Value) -> Option<f64> {
    v.as_f64().filter(|v| v.is_finite())
}
fn bound(center: f64, precision: f64, p: f64) -> (f64, f64) {
    let shift = 1e-9 * center.abs().max(1.0);
    (
        ((center * (1.0 - p) + shift) * precision).floor().max(0.0) / precision,
        ((center * (1.0 + p) - shift) * precision).ceil() / precision,
    )
}
fn bounds(hours: f64, raids: f64, p: f64) -> [f64; 4] {
    let (a, b) = bound(hours, 10.0, p);
    let (c, d) = bound(raids, 1.0, p);
    [a, b, c, d]
}
fn sql_num(value: ValueRef<'_>) -> Option<f64> {
    Some(match value {
        ValueRef::Null => return None,
        ValueRef::Integer(v) => v as f64,
        ValueRef::Real(v) => v,
        ValueRef::Text(s) => crate::arena::number(std::str::from_utf8(s).ok()?)?,
        _ => return None,
    })
    .filter(|v| v.is_finite())
}
fn baseline(
    db: &Connection,
    cycle: &str,
    aid: i64,
    hours: f64,
    raids: f64,
) -> rusqlite::Result<Value> {
    let [a, b, c, d] = bounds(hours, raids, 0.10);
    let [e, f, g, h] = bounds(hours, raids, 0.15);
    let [i, j, k, l] = bounds(hours, raids, 0.20);
    let [m, n, o, p] = bounds(hours, raids, 0.30);
    let coverage=db.query_row(&format!("{ELIGIBLE} SELECT
      SUM(CASE WHEN hours>=?7 AND hours<=?8 AND pmc_raids>=?9 AND pmc_raids<=?10 THEN 1 ELSE 0 END),
      SUM(CASE WHEN hours>=?11 AND hours<=?12 AND pmc_raids>=?13 AND pmc_raids<=?14 THEN 1 ELSE 0 END),
      SUM(CASE WHEN hours>=?15 AND hours<=?16 AND pmc_raids>=?17 AND pmc_raids<=?18 THEN 1 ELSE 0 END),
      COUNT(*) FROM eligible{RANGE}"),params![cycle,aid,m,n,o,p,a,b,c,d,e,f,g,h,i,j,k,l],|r|Ok([
        r.get::<_,Option<i64>>(0)?.unwrap_or(0),r.get::<_,Option<i64>>(1)?.unwrap_or(0),
        r.get::<_,Option<i64>>(2)?.unwrap_or(0),r.get::<_,i64>(3)?
    ]))?;
    let selected = coverage
        .into_iter()
        .zip([[a, b, c, d], [e, f, g, h], [i, j, k, l], [m, n, o, p]])
        .find_map(|(count, bounds)| (count >= 30).then_some(bounds));
    let range = if selected.is_some() { RANGE } else { "" };
    let mut statement=db.prepare_cached(&format!("{ELIGIBLE}
      SELECT pmc_raids,pmc_survived,pmc_deaths,pmc_kills,killed_pmc,longest_win_streak,prestige FROM eligible{range}
      ORDER BY aid LIMIT {}",LIMIT+1))?;
    let mut rows = if let Some([a, b, c, d]) = selected {
        statement.query(params![cycle, aid, a, b, c, d])?
    } else {
        statement.query(params![cycle, aid])?
    };
    let mut values: [Vec<f64>; 5] = std::array::from_fn(|_| Vec::new());
    let mut n = 0usize;
    while let Some(row) = rows.next()? {
        n += 1;
        if n > LIMIT {
            return Err(rusqlite::Error::InvalidQuery);
        }
        let val = |column| row.get_ref(column).map(sql_num);
        let (Some(raids), Some(survived), Some(deaths), Some(kills), Some(killed)) =
            (val(0)?, val(1)?, val(2)?, val(3)?, val(4)?)
        else {
            continue;
        };
        values[0].push(survived / raids * 100.0);
        values[1].push(if deaths > 0.0 {
            killed / deaths
        } else {
            killed
        });
        values[2].push(kills / raids);
        if let Some(streak) = val(5)? {
            values[3].push(streak);
        }
        if let Some(prestige) = val(6)? {
            values[4].push(prestige);
        }
    }
    let metrics = KEYS
        .into_iter()
        .zip(values)
        .filter(|(_, r)| !r.is_empty())
        .map(|(key, sample)| {
            let n = sample.len();
            let mean = sample.iter().fold(0.0, |sum, n| sum + n) / n as f64;
            let dev = sample.iter().fold(0.0, |sum, n| {
                let d = n - mean;
                sum + d * d
            }) / n as f64;
            (
                key.into(),
                json!({"n":n,"mean":mean,"std":dev.max(0.0).sqrt()}),
            )
        })
        .collect::<serde_json::Map<String, Value>>();
    Ok(json!({"n":n,"metrics":metrics}))
}
fn profile_stats(profile: &Value) -> Value {
    let p = &profile["seasonalStats"];
    let c = &profile["counters"];
    let s = &profile["staticSignals"];
    let raids = number(&c["pmcRaids"]).unwrap_or(0.0);
    let deaths = number(&c["pmcDeaths"]).unwrap_or(0.0);
    let killed = number(&c["killedPmc"]).unwrap_or(0.0);
    let kills = number(&c["pmcKills"]).unwrap_or(0.0);
    json!({"hoursPlayed":number(&profile["lifetimePvpHours"]).unwrap_or(0.0),
      "pmcRaids":raids,"pmcKdRatio":number(&p["pmcKdRatio"]).unwrap_or(if deaths>0.0{killed/deaths}else{killed}),
      "pmcSurvivalRate":number(&p["pmcSurvivalRate"]).unwrap_or(if raids>0.0{number(&c["pmcSurvived"]).unwrap_or(0.0)/raids*100.0}else{0.0}),
      "pmcKillsPerRaid":if raids>0.0{kills/raids}else{0.0},
      "prestige":number(&s["prestige"]).unwrap_or(0.0),"longestWinStreak":number(&s["longestWinStreak"]).unwrap_or(0.0)})
}
fn award_input(profile: &Value, reference: &Value) -> Value {
    let mut days = serde_json::Map::new();
    let mut ids = Vec::new();
    let starts = number(&reference["seasonStartsAt"]).unwrap_or(0.0);
    // Seasonal empty vs absent is significant; the legacy static list is used
    // only when the actual Seasonal achievement field is absent.
    if let Some(awards) = profile["seasonalAchievements"].as_array() {
        for row in awards {
            if let Some(id) = row["id"].as_str() {
                ids.push(id);
                if let Some(at) = number(&row["unlockedAt"]) {
                    days.insert(id.to_owned(), json!((at - starts) / DAY));
                }
            }
        }
    } else if let Some(legacy) = profile["staticSignals"]["achievementIds"].as_array() {
        ids.extend(legacy.iter().filter_map(Value::as_str));
    }
    let stats=reference["achievements"].as_array().into_iter().flatten().map(|row|{
        json!({"id":row["ach_id"],"eligibleN":row["eligibleN"],"owners":row["owners"],"meanHours":row["meanHours"],
          "earlyHours":row["earlyHours"],"samplePct":row["prevalencePct"],
          "unlockDayP20":if row["timestampOwners"].as_u64().unwrap_or(0)>0{row["unlockDayP20"].clone()}else{Value::Null}})
    }).collect::<Vec<_>>();
    json!({"seasonal":true,"ownedIds":ids,"playerUnlockDays":days,"stats":stats})
}
fn open(path: &Path, write: bool) -> rusqlite::Result<Connection> {
    let mode = if write {
        OpenFlags::SQLITE_OPEN_READ_WRITE
    } else {
        OpenFlags::SQLITE_OPEN_READ_ONLY
    };
    let db = Connection::open_with_flags(path, mode | OpenFlags::SQLITE_OPEN_NO_MUTEX)?;
    db.busy_timeout(Duration::from_millis(250))?;
    Ok(db)
}
pub(crate) fn evaluate(
    cache: &OwnerCache,
    cycle: &str,
    aid: i64,
    at: i64,
    write: bool,
) -> Result<Value> {
    if write && !Config::from_env().ready(cycle, now_ms()) {
        return Err("Seasonal publication only supports the active cycle".into());
    }
    let source = configured_path(
        &["PROGRESSION_SQLITE_PATH", "PROGRESSION_DB_PATH"],
        "/data/progression.db",
    );
    let source_identity = file_identity(&source);
    let mut db = open(&source, false)?;
    let tx = db.transaction()?;
    let Some(profile) = seasonal_reader::read(&tx, cycle, aid)? else {
        return Ok(json!({"state":"missing","published":false,"risk":null}));
    };
    let stats = profile_stats(&profile);
    let h = number(&stats["hoursPlayed"]).unwrap_or(0.0);
    let r = number(&stats["pmcRaids"]).unwrap_or(0.0);
    let (baseline, achievements) = if h > 0.0 && r > 0.0 {
        let baseline = baseline(&tx, cycle, aid, h, r)?;
        let refs = cache
            .get(&tx, &source, cycle, source_identity)?
            .map(|prepared| prepared.excluding(Some(aid)))
            .transpose()?
            .unwrap_or_default();
        let awards = if refs.is_null() {
            Value::Null
        } else {
            award_input(&profile, &refs)
        };
        (baseline, awards)
    } else {
        (Value::Null, Value::Null)
    };
    tx.commit()?;
    let risk = nonregular_risk::evaluate("seasonal", &stats, &baseline, &achievements);
    if !write {
        return Ok(json!({"state":"evaluated","published":false,"risk":risk}));
    }
    let updated = profile["profileUpdatedAt"]
        .as_i64()
        .ok_or("Missing source profile version")?;
    if seasonal_reader::job(&source, cycle, aid)? != profile {
        return Ok(json!({"state":"changed","published":false,"risk":null}));
    }
    let admin = configured_path(&["ADMIN_ANALYTICS_SQLITE_PATH"], "/data/admin-analytics.db");
    let mut db = open(&admin, true)?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let n = number(&risk["sampleN"]).unwrap_or(0.0);
    let score = number(&risk["score"]).ok_or("Invalid score")? as i64;
    let saved=tx.execute("INSERT INTO risk_evaluations
      (aid,mode,cycle_id,score,tier,factors_json,score_version,profile_updated_at,evaluated_at,sample_n,confidence,
      freshness_at,availability,profile_parser_version) VALUES (?1,'seasonal',?2,?3,?4,?5,2,?6,?7,?8,?9,?7,NULL,NULL)
      ON CONFLICT(aid,mode,cycle_id) DO UPDATE SET score=excluded.score,tier=excluded.tier,factors_json=excluded.factors_json,
      score_version=excluded.score_version,profile_updated_at=excluded.profile_updated_at,evaluated_at=excluded.evaluated_at,
      sample_n=excluded.sample_n,confidence=excluded.confidence,freshness_at=excluded.freshness_at,availability=NULL,profile_parser_version=NULL
      WHERE excluded.profile_updated_at>risk_evaluations.profile_updated_at OR
      (excluded.profile_updated_at=risk_evaluations.profile_updated_at AND excluded.score_version>=risk_evaluations.score_version
      AND excluded.evaluated_at>=risk_evaluations.evaluated_at)",
      params![aid,cycle,score,risk["tier"].as_str(),risk["factors"].to_string(),updated,at,n as i64,(n/30.0).min(1.0)])?>0;
    tx.commit()?;
    Ok(json!({"state":if saved{"published"}else{"retained"},"published":saved,"risk":risk}))
}
pub(crate) fn run() -> i32 {
    let mut args = std::env::args_os().skip(2).collect::<Vec<_>>();
    let write = args.last().is_some_and(|s| s == "--publish");
    if write {
        args.pop();
    }
    let arg = |v: &std::ffi::OsStr| {
        v.to_str()?
            .parse::<i64>()
            .ok()
            .filter(|n| (1..=MAX_SAFE).contains(n))
    };
    let cycle = args
        .first()
        .and_then(|v| v.to_str())
        .and_then(config::cycle)
        .filter(|c| c != "persistent");
    let ids = match args.get(1..).unwrap_or_default() {
        [aid] => arg(aid).map(|a| (a, now_ms())),
        [aid, at] => arg(aid).zip(arg(at)),
        _ => None,
    };
    let Some((cycle, (aid, at))) = cycle.zip(ids) else {
        eprintln!(
            "usage: tarkov-backend refresh-seasonal-risk CYCLE AID [EVALUATED_AT] [--publish]"
        );
        return 2;
    };
    match evaluate(&OwnerCache::default(), &cycle, aid, at, write) {
        Ok(value) => {
            crate::log_json(&value);
            0
        }
        Err(error) => {
            eprintln!("Seasonal risk unavailable: {error}");
            1
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    #[test]
    fn static_reference_skips_missing_but_retains_zero() {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch("CREATE TABLE player_profiles(mode TEXT,cycle_id TEXT,aid INTEGER,lifetime_pvp_hours REAL,confirmed_banned INTEGER);
            CREATE TABLE progression_snapshots(id INTEGER PRIMARY KEY,mode TEXT,cycle_id TEXT,aid INTEGER,
                profile_updated_at INTEGER,pmc_raids INTEGER,pmc_survived INTEGER,pmc_deaths INTEGER,
                pmc_kills INTEGER,killed_pmc INTEGER,longest_win_streak INTEGER,prestige INTEGER);
            CREATE TABLE excluded_players(aid INTEGER PRIMARY KEY);
            INSERT INTO player_profiles VALUES ('seasonal','cycle',1,100,0),('seasonal','cycle',2,100,0),('seasonal','cycle',3,100,0);
            INSERT INTO progression_snapshots VALUES
                (1,'seasonal','cycle',1,1,100,50,50,100,20,NULL,NULL),
                (2,'seasonal','cycle',2,1,100,50,50,100,20,0,0),
                (3,'seasonal','cycle',3,1,100,50,50,100,20,10,2);").unwrap();
        let result = baseline(&db, "cycle", 999, 100.0, 100.0).unwrap();
        assert_eq!(result["n"], 3);
        assert_eq!(result["metrics"]["pmc_survival_rate"]["n"], 3);
        for (key, mean) in [("longest_win_streak", 5.0), ("prestige", 1.0)] {
            assert_eq!(
                result["metrics"][key],
                json!({"n":2,"mean":mean,"std":mean})
            );
        }
    }

    #[test]
    fn prepared_owner_cache_reuses_only_the_same_committed_source_revision() {
        let path = std::env::temp_dir().join(format!(
            "tarkov-seasonal-risk-cache-{}-{}.db",
            std::process::id(),
            now_ms()
        ));
        let mut writer = Connection::open(&path).unwrap();
        writer.execute_batch("CREATE TABLE season_cycles(mode TEXT,cycle_id TEXT,starts_at INTEGER);
         CREATE TABLE player_profiles(mode TEXT,cycle_id TEXT,aid INTEGER,lifetime_pvp_hours REAL,confirmed_banned INTEGER);
         CREATE TABLE progression_snapshots(id INTEGER PRIMARY KEY,mode TEXT,cycle_id TEXT,aid INTEGER,
          profile_updated_at INTEGER,pmc_raids INTEGER,achievements TEXT);
         CREATE TABLE excluded_players(aid INTEGER PRIMARY KEY);
         CREATE TABLE risk_population_revisions(scope TEXT PRIMARY KEY,revision INTEGER);
         INSERT INTO risk_population_revisions VALUES('seasonal',1);
         INSERT INTO season_cycles VALUES('seasonal','cycle-1',1700000000000);
         INSERT INTO player_profiles VALUES('seasonal','cycle-1',123,120,0);
         INSERT INTO progression_snapshots VALUES(1,'seasonal','cycle-1',123,1,1,'[\"known\"]');
         CREATE TRIGGER source_revision AFTER UPDATE OF achievements ON progression_snapshots
           BEGIN UPDATE risk_population_revisions SET revision=revision+1 WHERE scope='seasonal'; END;").unwrap();
        let original_identity = file_identity(&path);
        let db = open(&path, false).unwrap();
        let cache = OwnerCache::default();
        let get = || {
            cache
                .get(&db, &path, "cycle-1", original_identity)
                .unwrap()
                .unwrap()
        };
        let initial = get();
        assert!(Arc::ptr_eq(&initial, &get()));
        assert_eq!(
            initial.excluding(None).unwrap()["achievements"][0]["ach_id"],
            "known"
        );
        {
            let tx = writer.transaction().unwrap();
            tx.execute("UPDATE progression_snapshots SET achievements='[]'", [])
                .unwrap();
            tx.rollback().unwrap();
        }
        assert!(Arc::ptr_eq(&initial, &get()));
        writer
            .execute("UPDATE progression_snapshots SET achievements='[]'", [])
            .unwrap();
        let after = get();
        assert!(!Arc::ptr_eq(&initial, &after));
        assert_eq!(after.excluding(None).unwrap()["achievements"], json!([]));
        drop(writer);
        // Keep the old descriptor alive, then atomically replace its configured
        // path with a different SQLite file carrying the same schema and revision.
        let replacement_path = path.with_extension("replacement.db");
        std::fs::copy(&path, &replacement_path).unwrap();
        {
            let replacement = Connection::open(&replacement_path).unwrap();
            replacement
                .execute(
                    "UPDATE progression_snapshots SET achievements='[\"replacement\"]'",
                    [],
                )
                .unwrap();
            replacement
                .execute(
                    "UPDATE risk_population_revisions SET revision=2 WHERE scope='seasonal'",
                    [],
                )
                .unwrap();
        }
        let old_path = path.with_extension("old.db");
        std::fs::rename(&path, &old_path).unwrap();
        std::fs::rename(&replacement_path, &path).unwrap();
        assert!(CacheKey::read(&path, "cycle-1", &db, original_identity).is_none());
        let old_rows = cache
            .get(&db, &path, "cycle-1", original_identity)
            .unwrap()
            .unwrap();
        assert_eq!(old_rows.excluding(None).unwrap()["achievements"], json!([]));
        let replacement_identity = file_identity(&path);
        let current = open(&path, false).unwrap();
        let latest = cache
            .get(&current, &path, "cycle-1", replacement_identity)
            .unwrap()
            .unwrap();
        assert_eq!(
            latest.excluding(None).unwrap()["achievements"][0]["ach_id"],
            "replacement"
        );
        assert!(Arc::ptr_eq(
            &latest,
            &cache
                .get(&current, &path, "cycle-1", replacement_identity)
                .unwrap()
                .unwrap()
        ));
        let alias = path.with_extension("alias.db");
        std::os::unix::fs::symlink(&path, &alias).unwrap();
        let alias_identity = file_identity(&alias);
        let through_alias = open(&alias, false).unwrap();
        assert!(Arc::ptr_eq(
            &latest,
            &cache
                .get(&through_alias, &alias, "cycle-1", alias_identity)
                .unwrap()
                .unwrap()
        ));
        std::fs::remove_file(&alias).unwrap();
        std::os::unix::fs::symlink(&old_path, &alias).unwrap();
        assert!(CacheKey::read(&alias, "cycle-1", &through_alias, alias_identity).is_none());
        drop(through_alias);
        std::fs::remove_file(alias).unwrap();
        drop(current);
        drop(db);
        std::fs::remove_file(old_path).unwrap();
        std::fs::remove_file(path).unwrap();
    }
}
