use crate::{
    arena_feed,
    arena_normalized_writer::{self, COUNTERS, LeaseLost, METRICS},
    arena_queue::{Lease, Settings},
    arena_wire, now_ms,
    progression_timeline::stats_json,
    tracked_profile_sync,
};
use rusqlite::{Connection, TransactionBehavior, params, types::ValueRef};
use serde::Serialize;
use serde_json::{Map, Value, json};
use std::{
    collections::{BTreeMap, HashSet},
    env,
    error::Error,
    path::Path,
    time::Instant,
};
type AnyResult<T> = Result<T, Box<dyn Error>>;
const MODES: [(&str, &str); 6] = [
    ("overall", "UnrankedOverall"),
    ("teamFight", "UnrankedTeamFight"),
    ("lastHero", "UnrankedLastHero"),
    ("checkpoint", "UnrankedCheckPoint"),
    ("blastGang", "UnrankedBlastGang"),
    ("shootOutDuo", "UnrankedShootOutDuo"),
];
const BATCH: usize = 128;
const MAX_SAFE: i64 = 9_007_199_254_740_991;
const STAGES: [(i64, &str, &str); 3] = [
    (
        2,
        "offline_v2_to_v4_complete",
        "offline_v2_to_v4_publication_pending",
    ),
    (
        3,
        "offline_v3_to_v4_complete",
        "offline_v3_to_v4_publication_pending",
    ),
    (
        4,
        "offline_v4_to_v5_complete",
        "offline_v4_to_v5_publication_pending",
    ),
];
#[derive(Default, Serialize)]
#[serde(rename_all = "camelCase")]
struct Score {
    status: &'static str,
    candidates: usize,
    migrated: usize,
    invalid: usize,
    mixed: usize,
    stale: usize,
    network: usize,
}
struct Row {
    mode: String,
    parser: i64,
    updated: i64,
    captured: i64,
    raw: String,
    hours: Value,
    best: Value,
    stats: Vec<Value>,
}
enum Plan {
    Invalid,
    Mixed,
    Recoverable {
        parsed: Value,
        updated: i64,
        captured: i64,
    },
}
fn sql_value(value: ValueRef<'_>) -> Value {
    match value {
        ValueRef::Integer(i) => json!(i),
        ValueRef::Real(n) => json!(n),
        ValueRef::Null => Value::Null,
        _ => json!("non-numeric database value"),
    }
}
fn equal_value(v: &Value, w: &Value) -> bool {
    if let (Some(v), Some(w)) = (v.as_f64(), w.as_f64()) {
        v == w
    } else {
        v.is_null() && w.is_null()
    }
}
fn load(db: &Connection, aid: i64) -> rusqlite::Result<Vec<Row>> {
    let projection = COUNTERS
        .iter()
        .map(|(_, col)| *col)
        .chain(METRICS)
        .collect::<Vec<_>>()
        .join(",");
    let mut query=db.prepare(&format!("SELECT arena_mode,parser_version,upstream_version,fetched_at,raw_json,hours,best_arp,{projection}
        FROM arena_mode_stats WHERE aid=?1 ORDER BY arena_mode"))?;
    query
        .query_map([aid], |row| {
            Ok(Row {
                mode: row.get(0)?,
                parser: row.get(1)?,
                updated: row.get(2)?,
                captured: row.get(3)?,
                raw: row.get_ref(4)?.as_str().unwrap_or_default().to_owned(),
                hours: sql_value(row.get_ref(5)?),
                best: sql_value(row.get_ref(6)?),
                stats: (7..28)
                    .map(|i| row.get_ref(i).map(sql_value))
                    .collect::<rusqlite::Result<_>>()?,
            })
        })?
        .collect()
}
fn classify(aid: i64, rows: &[Row], parser: i64) -> Plan {
    if rows.len() != 6
        || !MODES
            .iter()
            .all(|(mode, _)| rows.iter().any(|row| row.mode == *mode))
        || !(1..=MAX_SAFE).contains(&aid)
    {
        return Plan::Invalid;
    }
    let (updated, captured) = (rows[0].updated, rows[0].captured);
    if rows
        .iter()
        .any(|row| row.updated != updated || row.captured != captured || row.parser != parser)
    {
        return Plan::Mixed;
    }
    if !(1..=MAX_SAFE).contains(&updated) || !(1..=MAX_SAFE).contains(&captured) {
        return Plan::Invalid;
    }
    let hours = &rows[0].hours;
    if !hours.is_null() && !hours.as_f64().is_some_and(|n| n.is_finite() && n >= 0.0) {
        return Plan::Invalid;
    }
    let mut groups = Map::new();
    for row in rows {
        let Some(raw) = stats_json::decode(&row.raw) else {
            return Plan::Invalid;
        };
        let (Some(source), Some(normal)) = (
            raw.get("sourceCounters"),
            raw.get("normalized").and_then(Value::as_object),
        ) else {
            return Plan::Invalid;
        };
        if (!source.is_null() && !source.is_object())
            || normal.get("mode").and_then(Value::as_str) != Some(row.mode.as_str())
            || !equal_value(hours, &row.hours)
            || !normal
                .get("hours")
                .is_some_and(|value| equal_value(value, &row.hours))
            || !normal
                .get("bestArp")
                .is_some_and(|value| equal_value(value, &row.best))
        {
            return Plan::Invalid;
        }
        if row.mode == "overall"
            && !matches!(
                normal.get("source").and_then(Value::as_str),
                Some("upstream" | "complete_mode_sum" | "unavailable")
            )
        {
            return Plan::Invalid;
        }
        let (Some(counters), Some(metrics)) = (
            normal.get("counters").and_then(Value::as_object),
            normal.get("metrics").and_then(Value::as_object),
        ) else {
            return Plan::Invalid;
        };
        if !COUNTERS
            .iter()
            .map(|(key, _)| counters.get(*key))
            .chain(METRICS.map(|key| metrics.get(key)))
            .zip(&row.stats)
            .all(|(value, column)| value.is_some_and(|value| equal_value(value, column)))
        {
            return Plan::Invalid;
        }
        let group = MODES
            .iter()
            .find(|(key, _)| *key == row.mode)
            .expect("validated Arena mode")
            .1;
        groups.insert(group.into(), source.clone());
    }
    let reconstructed = json!({"aid":aid,"updated":updated,"info":{"nickname":"Unknown","side":"Unknown","experience":0,"prestigeLevel":0},
        "stat":{"totalInGameTime":hours.as_f64().map(|n|n*3600.0),"arenaOverAllCounters":groups}});
    match arena_wire::parse(&reconstructed) {
        Ok(parsed)
            if parsed["stats"]["arenaProfile"]["profileUpdatedAt"].as_i64() == Some(updated) =>
        {
            Plan::Recoverable {
                parsed,
                updated,
                captured,
            }
        }
        _ => Plan::Invalid,
    }
}
fn fence(db: &Connection, lease_owner: &str, lease_age: i64) -> AnyResult<()> {
    let now = now_ms();
    if db.execute("UPDATE arena_profile_sync_lease SET heartbeat_at=?1 WHERE id=1 AND owner=?2 AND heartbeat_at BETWEEN ?3 AND ?1",
        params![now,lease_owner,now-lease_age])?!=1 {return Err(LeaseLost.into());}
    Ok(())
}
fn drain_stage(
    lease: &mut Lease,
    until: Instant,
    (parser, complete, pending): (i64, &str, &str),
) -> AnyResult<Score> {
    if arena_feed::get(&lease.db, complete)?.as_deref() == Some("1") {
        return Ok(Score {
            status: "already_complete",
            ..Score::default()
        });
    }
    let mut result = Score {
        status: "interrupted",
        ..Score::default()
    };
    let mut after = 0;
    let mut processed = HashSet::new();
    while Instant::now() < until {
        let mut search = lease.db.prepare(
            "SELECT DISTINCT p.aid FROM arena_mode_stats p WHERE parser_version=?1 AND aid>?2
          AND NOT EXISTS(SELECT 1 FROM excluded_players e WHERE e.aid=p.aid) ORDER BY aid LIMIT ?3",
        )?;
        let ids = search
            .query_map(params![parser, after, BATCH as i64], |r| r.get::<_, i64>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        drop(search);
        if ids.is_empty() {
            let mut check = lease.db.prepare(
                "SELECT DISTINCT aid FROM arena_mode_stats p WHERE parser_version=?1
                AND NOT EXISTS(SELECT 1 FROM excluded_players e WHERE e.aid=p.aid)",
            )?;
            let mut unseen = false;
            for row in check.query_map([parser], |r| r.get::<_, i64>(0))? {
                if !processed.contains(&row?) {
                    unseen = true;
                    break;
                }
            }
            if unseen {
                after = 0;
                continue;
            }
            result.status = "complete";
            break;
        }
        after = *ids.last().expect("batch is nonempty");
        let mut planned = Vec::with_capacity(ids.len());
        for aid in ids {
            if !processed.insert(aid) {
                continue;
            }
            let rows = load(&lease.db, aid)?;
            let version = rows.iter().map(|r| r.updated).max().unwrap_or(1).max(1);
            let plan = classify(aid, &rows, parser);
            planned.push((aid, version, rows, plan));
        }
        if Instant::now() >= until {
            break;
        }
        let tx = lease
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        fence(&tx, &lease.owner, lease.age)?;
        // A replay rewrites the normalized current/history rows without touching
        // mode_players, so the existing profile trigger cannot journal it.
        let has_leaderboard_journal = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_schema
            WHERE type='table' AND name='leaderboard_profile_changes')",
            [],
            |r| r.get::<_, bool>(0),
        )?;
        let mut accepted = 0;
        for (aid, version, rows, plan) in planned {
            result.candidates += 1;
            if tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM excluded_players WHERE aid=?1)",
                [aid],
                |row| row.get::<_, bool>(0),
            )? {
                continue;
            }
            match plan {
                Plan::Recoverable {
                    parsed,
                    updated,
                    captured,
                } => {
                    let mut verify=tx.prepare("SELECT EXISTS(SELECT 1 FROM arena_mode_stats WHERE aid=?1
                       AND arena_mode=?2 AND parser_version=?3 AND upstream_version=?4 AND fetched_at=?5 AND raw_json=?6)")?;
                    let mut exact = true;
                    for row in &rows {
                        exact &= verify.query_row(
                            params![
                                aid,
                                row.mode,
                                row.parser,
                                row.updated,
                                row.captured,
                                row.raw
                            ],
                            |row| row.get::<_, bool>(0),
                        )?;
                    }
                    drop(verify);
                    if exact {
                        let mut writes = arena_normalized_writer::Summary {
                            aid,
                            upstream_version: updated,
                            ..Default::default()
                        };
                        arena_normalized_writer::write_rows(&tx, &parsed, captured, &mut writes)?;
                        if has_leaderboard_journal
                            && (writes.current_rows > 0 || writes.history_rows > 0)
                        {
                            tx.prepare_cached("INSERT INTO leaderboard_profile_changes(mode,aid,revision,changed_at)
                                VALUES ('arena',?1,1,?2) ON CONFLICT(mode,aid) DO UPDATE SET
                                change_id=excluded.change_id,revision=leaderboard_profile_changes.revision+1,
                                changed_at=excluded.changed_at")?.execute(params![aid,now_ms()])?;
                        }
                        accepted += 1;
                        continue;
                    }
                    result.stale += 1;
                }
                Plan::Mixed => result.mixed += 1,
                Plan::Invalid => result.invalid += 1,
            }
            tx.execute("INSERT INTO arena_profile_sync_queue(aid,feed_updated_at,schema_version,status,updated_at)
              VALUES(?1,?2,?3,'pending',?4) ON CONFLICT(aid) DO UPDATE
              SET feed_updated_at=MAX(feed_updated_at,excluded.feed_updated_at),
                  schema_version=MAX(schema_version,excluded.schema_version),status='pending',
                  attempts=0,http_status=NULL,error=NULL,last_run_id=NULL,updated_at=excluded.updated_at",
              params![aid,version,arena_wire::PARSER_VERSION,now_ms()])?;
            result.network += 1;
        }
        if accepted > 0 {
            result.migrated += accepted;
            arena_feed::set(&tx, pending, "1")?;
            let generation = arena_feed::get(&tx, "dynamic_cache_version")?
                .and_then(|v| v.parse::<i64>().ok())
                .unwrap_or(0);
            arena_feed::set(
                &tx,
                "dynamic_cache_version",
                &generation.saturating_add(1).to_string(),
            )?;
        }
        tx.commit()?;
    }
    if result.status == "complete" {
        if arena_feed::get(&lease.db, pending)?.as_deref() == Some("1")
            && !tracked_profile_sync::mark_average_dirty("arena", now_ms())
        {
            result.status = "interrupted";
            return Ok(result);
        }
        let tx = lease
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        fence(&tx, &lease.owner, lease.age)?;
        arena_feed::set(&tx, complete, "1")?;
        tx.execute(
            "DELETE FROM arena_profile_sync_meta WHERE key=?1",
            [pending],
        )?;
        tx.commit()?;
    }
    Ok(result)
}
fn supported(db: &Connection) -> AnyResult<bool> {
    let pk: Option<String> = db.query_row(
        "SELECT GROUP_CONCAT(name,',') FROM
        (SELECT name FROM pragma_table_info('arena_mode_stats_history') WHERE pk>0 ORDER BY pk)",
        [],
        |r| r.get(0),
    )?;
    if pk.as_deref() != Some("aid,arena_mode,upstream_version,parser_version") {
        return Ok(false);
    }
    let fields = [
        "aid",
        "arena_mode",
        "hours",
        "best_arp",
        "upstream_version",
        "parser_version",
        "fetched_at",
        "raw_json",
    ]
    .into_iter()
    .chain(COUNTERS.map(|(_, col)| col))
    .chain(METRICS);
    let fields = fields.collect::<Vec<_>>();
    for table in ["arena_mode_stats", "arena_mode_stats_history"] {
        let mut stmt = db.prepare("SELECT name FROM pragma_table_info(?1)")?;
        let actual = stmt
            .query_map([table], |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<HashSet<_>>>()?;
        if !fields.iter().all(|f| actual.contains(*f)) {
            return Ok(false);
        }
    }
    Ok(true)
}
fn run_job(path: &Path) -> AnyResult<Value> {
    let config = Settings::load(path.to_owned())?;
    if config.budget.is_zero() {
        return Ok(json!({"stopped":true,"migrations":{}}));
    }
    let until = Instant::now() + config.budget;
    arena_feed::init(path)?;
    let mut lease = Lease::take(&config)?;
    run_held(&mut lease, until)
}
pub(crate) fn run_held(lease: &mut Lease, until: Instant) -> AnyResult<Value> {
    let mut results = BTreeMap::new();
    if !supported(&lease.db)? {
        return Ok(json!({"stopped":true,"stopReason":"unsupported_schema","migrations":results}));
    }
    for stage in STAGES {
        let score = drain_stage(lease, until, stage)?;
        let interrupted = score.status == "interrupted";
        results.insert(format!("v{}", stage.0), score);
        if interrupted {
            return Ok(json!({"stopped":true,"migrations":results}));
        }
    }
    Ok(json!({"stopped":false,"migrations":results}))
}
pub(crate) fn run() -> i32 {
    let args: Vec<_> = env::args_os().skip(2).collect();
    let [path] = args.as_slice() else {
        eprintln!("usage: tarkov-backend repair-arena-parser-history PLAYERS");
        return 2;
    };
    match run_job(Path::new(path)) {
        Ok(result) => {
            crate::log_json(&result);
            0
        }
        Err(error) => {
            eprintln!("Arena parser repair failed: {error}");
            if error
                .downcast_ref::<rusqlite::Error>()
                .and_then(rusqlite::Error::sqlite_error_code)
                .is_some_and(|c| {
                    matches!(
                        c,
                        rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked
                    )
                })
            {
                75
            } else {
                1
            }
        }
    }
}
