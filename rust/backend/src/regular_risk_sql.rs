//! Re-evaluate one already captured Regular profile from existing SQLite
//! publications. A missing or unreadable source never changes risk or bans.
use crate::{compute::Worker, now_ms, regular_risk, tracked_pve_http::configured_path};
use rusqlite::{
    Connection, OpenFlags, OptionalExtension, TransactionBehavior, params, types::ValueRef,
};
use serde_json::{Value, json};
use std::{collections::HashSet, path::Path, time::Duration};

const MAX_SAFE: i64 = 9_007_199_254_740_991;
const VERSION: i64 = 4;
const MAX_IDS: usize = 512;
const OWNER_ELIGIBILITY: &str = "hours > 0 AND hours < 1e100
  AND EXISTS(SELECT 1 FROM players p WHERE p.aid=regular_risk_achievement_owners.aid)
  AND aid NOT IN(SELECT aid FROM excluded_players)";

fn scalar(value: &Value) -> Option<f64> {
    value.as_f64().filter(|n| n.is_finite())
}
fn int(value: &Value) -> Option<i64> {
    scalar(value)
        .filter(|n| n.fract() == 0.0 && (0.0..=MAX_SAFE as f64).contains(n))
        .map(|n| n as i64)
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
fn axis(center: f64, precision: f64) -> (f64, f64) {
    let epsilon = 1e-9 * center.abs().max(1.0);
    (
        ((center * (1.0 - 0.30) + epsilon) * precision)
            .floor()
            .max(0.0)
            / precision,
        ((center * (1.0 + 0.30) - epsilon) * precision).ceil() / precision,
    )
}
fn sql_num(value: ValueRef<'_>) -> Value {
    match value {
        ValueRef::Integer(value) => json!(value),
        ValueRef::Real(value) => json!(value),
        _ => Value::Null,
    }
}
fn comparison(db: &Connection, aid: i64, hours: f64, raids: f64) -> rusqlite::Result<Value> {
    let (lo_h, hi_h) = axis(hours, 10.0);
    let (lo_r, hi_r) = axis(raids, 1.0);
    let mut statement=db.prepare_cached(
        "SELECT aid,hours,risk_raids,risk_deaths,risk_survived,risk_kills,risk_killed_pmc,risk_streak,risk_prestige
        FROM players WHERE hours>=?1 AND hours<=?2 AND pmc_raids>=?3 AND pmc_raids<=?4
        AND aid!=?5 AND NOT EXISTS(SELECT 1 FROM excluded_players e WHERE e.aid=players.aid)
        AND risk_raids>0 ORDER BY ABS(hours-?6)/?7+ABS(pmc_raids-?8)/?9,aid LIMIT 2000")?;
    let rows=statement.query_map(params![lo_h,hi_h,lo_r,hi_r,aid,hours,hours.max(1.0),raids,raids.max(1.0)],|row|{
        let v=|index|row.get_ref(index).map(sql_num);
        Ok(json!({"aid":v(0)?,"hours":v(1)?,"raw":{"raids":v(2)?,"deaths":v(3)?,"survived":v(4)?,
            "kills":v(5)?,"killedPmc":v(6)?,"streak":v(7)?,"prestige":v(8)?}}))
    })?.collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(regular_risk::baseline(
        &rows,
        &json!({"hours":hours,"pmcRaids":raids}),
        &json!(aid),
    ))
}
fn table(db: &Connection, name: &str) -> rusqlite::Result<bool> {
    db.query_row(
        "SELECT 1 FROM sqlite_schema WHERE type='table' AND name=?1",
        [name],
        |_| Ok(true),
    )
    .optional()
    .map(|value| value.unwrap_or(false))
}
fn population(db: &Connection) -> rusqlite::Result<f64> {
    if table(db, "regular_risk_reference_state")?
        && let Some(n) = db
            .query_row(
                "SELECT total FROM regular_risk_reference_state WHERE id=1",
                [],
                |row| row.get::<_, f64>(0),
            )
            .optional()?
    {
        return Ok((n - 1.0).max(0.0));
    }
    if !table(db, "achievement_baseline_publications")? {
        return Ok(0.0);
    }
    let count=db.query_row("SELECT generation,generated_at,total,achievements_json FROM achievement_baseline_publications
        WHERE mode='regular' AND length(CAST(achievements_json AS BLOB))<=1048576",[],|row|{
        let entries=serde_json::from_str::<Value>(row.get_ref(3)?.as_str().unwrap_or_default()).unwrap_or_default();
        let data=json!({"mode":"regular","generation":row.get::<_,i64>(0)?,
            "generated_at":row.get::<_,i64>(1)?,"total":row.get::<_,f64>(2)?,"achievements":entries});
        Ok(crate::achievements::parse_published(&data,now_ms()).and_then(|v|scalar(&v["total"])))
    }).optional()?.flatten().unwrap_or(0.0);
    Ok((count - 1.0).max(0.0))
}
fn achievement(db: &Connection, aid: i64, ids: &[&str]) -> rusqlite::Result<Value> {
    let mut seen = HashSet::new();
    let ids = ids
        .iter()
        .copied()
        .filter(|id| !regular_risk::EVENTS.contains(id) && seen.insert(*id))
        .collect::<Vec<_>>();
    if ids.len() > MAX_IDS || ids.iter().any(|id| id.len() > 160) {
        return Err(rusqlite::Error::InvalidQuery);
    }
    let total = population(db)?;
    let mut data = Vec::with_capacity(ids.len());
    if !ids.is_empty() {
        let mut aggregate = db.prepare_cached(&format!(
            "SELECT COUNT(*),AVG(hours) FROM regular_risk_achievement_owners
            WHERE ach_id=?1 AND aid!=?2 AND {OWNER_ELIGIBILITY}"
        ))?;
        let mut boundary=db.prepare_cached(&format!("SELECT hours FROM regular_risk_achievement_owners
            WHERE ach_id=?1 AND aid!=?2 AND {OWNER_ELIGIBILITY} ORDER BY hours,aid LIMIT 1 OFFSET ?3"))?;
        for id in &ids {
            let (n, mean) = aggregate.query_row(params![id, aid], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, Option<f64>>(1)?.unwrap_or(0.0),
                ))
            })?;
            // For an aggregate source not yet available, do not manufacture
            // rare evidence. Null maps to the legacy NaN sentinel on the wire.
            let p20 = if n > 0 {
                boundary.query_row(params![id, aid, (n - 1) / 5], |r| r.get::<_, f64>(0))?
            } else {
                0.0
            };
            data.push(
                json!({"id":id,"owners":n,"hoursOwners":n,"meanHours":mean,"earlyHours":p20,
                "samplePct":(total>0.0).then(||n as f64/total*100.0)}),
            );
        }
    }
    Ok(json!({"ownedIds":ids,"stats":data}))
}
fn evaluate(path: &Path, aid: i64, snapshot: &Value) -> rusqlite::Result<Value> {
    let stats = &snapshot["stats"];
    let ids = snapshot["achievementIds"]
        .as_array()
        .ok_or(rusqlite::Error::InvalidQuery)?
        .iter()
        .map(Value::as_str)
        .collect::<Option<Vec<_>>>()
        .ok_or(rusqlite::Error::InvalidQuery)?;
    let mut db = open(path, false)?;
    let read = db.transaction()?;
    let baseline = match (scalar(&stats["hoursPlayed"]), scalar(&stats["pmcRaids"])) {
        (Some(hours), Some(raids)) if hours > 0.0 && raids > 0.0 => {
            comparison(&read, aid, hours, raids)?
        }
        _ => Value::Null,
    };
    let achievements = achievement(&read, aid, &ids)?;
    read.commit()?;
    Ok(regular_risk::score(stats, &baseline, &achievements))
}
fn publish(
    path: &Path,
    aid: i64,
    at: i64,
    snapshot: &Value,
    risk: &Value,
) -> rusqlite::Result<bool> {
    let updated = int(&snapshot["stats"]["profileUpdatedAt"])
        .filter(|n| *n > 0)
        .ok_or(rusqlite::Error::InvalidQuery)?;
    let parser = int(&snapshot["stats"]["pvpStatsParserVersion"]).unwrap_or(0);
    let mut db = open(path, true)?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let changed=tx.execute("INSERT INTO risk_evaluations
        (aid,mode,cycle_id,score,tier,factors_json,score_version,profile_updated_at,evaluated_at,sample_n,confidence,
         freshness_at,availability,profile_parser_version) VALUES (?1,'regular','persistent',?2,?3,?4,?5,?6,?7,?8,?9,?7,?10,?11)
        ON CONFLICT(aid,mode,cycle_id) DO UPDATE SET score=excluded.score,tier=excluded.tier,factors_json=excluded.factors_json,
         score_version=excluded.score_version,profile_updated_at=excluded.profile_updated_at,evaluated_at=excluded.evaluated_at,
         sample_n=excluded.sample_n,confidence=excluded.confidence,freshness_at=excluded.freshness_at,
         availability=excluded.availability,profile_parser_version=excluded.profile_parser_version
        WHERE excluded.profile_updated_at>risk_evaluations.profile_updated_at OR
         (excluded.profile_updated_at=risk_evaluations.profile_updated_at AND excluded.score_version>=risk_evaluations.score_version
          AND excluded.profile_parser_version>=COALESCE(risk_evaluations.profile_parser_version,0)
          AND excluded.evaluated_at>=risk_evaluations.evaluated_at)",
        params![aid,risk["score"].as_i64(),risk["tier"].as_str(),risk["factors"].to_string(),VERSION,updated,at,
            int(&risk["sampleN"]),scalar(&risk["confidence"]),risk["availability"].as_str(),parser])?;
    tx.commit()?;
    Ok(changed > 0)
}
pub(crate) async fn refresh_with_worker(
    worker: &Worker,
    aid: i64,
    at: i64,
    write: bool,
) -> Result<Value, String> {
    let get = || worker.compute(json!({"kind":"stored_pvp_snapshot_v2","args":[aid]}));
    let snapshot = get()
        .await
        .map_err(|_| "stored Regular profile unavailable".to_owned())?
        .value;
    if snapshot.is_null() {
        return Ok(json!({"state":"missing","published":false,"risk":null}));
    }
    if snapshot["aid"].as_i64() != Some(aid)
        || snapshot["mode"] != "regular"
        || !snapshot["stats"].is_object()
    {
        return Err("invalid stored Regular profile".to_owned());
    }
    let players = configured_path(&["SQLITE_PATH"], "/data/players.db");
    let s = snapshot.clone();
    let score = tokio::task::spawn_blocking(move || evaluate(&players, aid, &s))
        .await
        .map_err(|_| "Regular risk calculation stopped".to_owned())?
        .map_err(|_| "Regular risk reference unavailable".to_owned())?;
    if !write {
        return Ok(json!({"state":"evaluated","published":false,"risk":score}));
    }
    let latest = get()
        .await
        .map_err(|_| "stored Regular profile unavailable".to_owned())?
        .value;
    if latest != snapshot {
        return Ok(json!({"state":"changed","published":false,"risk":null}));
    }
    let admin = configured_path(&["ADMIN_ANALYTICS_SQLITE_PATH"], "/data/admin-analytics.db");
    tokio::task::spawn_blocking(move||publish(&admin,aid,at,&snapshot,&score)
            .map(|wrote|json!({"state":if wrote{"published"}else{"retained"},"published":wrote,"risk":score})))
            .await.map_err(|_|"Regular risk publication stopped".to_owned())?
            .map_err(|_|"Regular risk publication unavailable".to_owned())
}
async fn refresh(aid: i64, at: i64, write: bool) -> Result<Value, String> {
    let worker = Worker::start()?;
    let result = refresh_with_worker(&worker, aid, at, write).await;
    worker.stop().await;
    result
}
pub(crate) fn run() -> i32 {
    let mut args = std::env::args_os().skip(2).collect::<Vec<_>>();
    let write = args.last().is_some_and(|s| s == "--publish");
    if write {
        args.pop();
    }
    let positive = |value: &std::ffi::OsStr| {
        value
            .to_str()?
            .parse::<i64>()
            .ok()
            .filter(|n| (1..=MAX_SAFE).contains(n))
    };
    let args = match args.as_slice() {
        [aid] => positive(aid).map(|aid| (aid, now_ms())),
        [aid, at] => positive(aid).zip(positive(at)),
        _ => None,
    };
    let Some((aid, at)) = args else {
        eprintln!("usage: tarkov-backend refresh-regular-risk AID [EVALUATED_AT] [--publish]");
        return 2;
    };
    let result = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .map_err(|_| "Regular risk runtime unavailable".to_owned())
        .and_then(|runtime| runtime.block_on(refresh(aid, at, write)));
    match result {
        Ok(value) => {
            crate::log_json(&value);
            0
        }
        Err(error) => {
            eprintln!("{error}");
            1
        }
    }
}
