//! Native PvE risk for the last stored profile; reads only the PvE publication
//! and PvE comparison population. No review or ban action.
use crate::{
    nonregular_risk, now_ms, progression_timeline::stats_json, tracked_pve_http::configured_path,
};
use rusqlite::{Connection, OpenFlags, OptionalExtension, TransactionBehavior, params};
use serde_json::{Value, json};
use std::{path::Path, time::Duration};

const MAX_SAFE: i64 = 9_007_199_254_740_991;
const TARGET: i64 = 30;
const METRICS: [&str; 4] = [
    "pmc_survival_rate",
    "pmc_kd_ratio",
    "pmc_kills_per_raid",
    "longest_win_streak",
];
const POP: &str = "mode='pve' AND hours>0 AND pmc_raids>0 AND aid!=?1";
const RANGE: &str = "hours>=?2 AND hours<=?3 AND pmc_raids>=?4 AND pmc_raids<=?5";
const EXCLUDED: &str = "NOT EXISTS(SELECT 1 FROM excluded_players e WHERE e.aid=p.aid)";

fn scalar(value: &Value) -> Option<f64> {
    value.as_f64().filter(|n| n.is_finite())
}
fn positive(value: &Value) -> Option<i64> {
    scalar(value)
        .filter(|n| n.fract() == 0.0 && (1.0..=MAX_SAFE as f64).contains(n))
        .map(|n| n as i64)
}
fn open(path: &Path, write: bool) -> rusqlite::Result<Connection> {
    let mode = if write {
        OpenFlags::SQLITE_OPEN_READ_WRITE
    } else {
        OpenFlags::SQLITE_OPEN_READ_ONLY
    };
    let conn = Connection::open_with_flags(path, mode | OpenFlags::SQLITE_OPEN_NO_MUTEX)?;
    conn.busy_timeout(Duration::from_millis(250))?;
    Ok(conn)
}
#[derive(Clone, PartialEq)]
pub(crate) struct StoredPve {
    pub(crate) stats: Value,
    pub(crate) ids: Vec<String>,
    pub(crate) revision: i64,
    pub(crate) fetched_at: i64,
}
pub(crate) fn read(db: &Connection, aid: i64) -> rusqlite::Result<Option<StoredPve>> {
    db.query_row("SELECT COALESCE(profile_updated_at,0),COALESCE(fetched_at,0),
          CASE WHEN length(CAST(stats_json AS BLOB)) <= 12582912 THEN stats_json END,
          CASE WHEN achievements IS NULL THEN '[]' WHEN length(CAST(achievements AS BLOB)) <= 262144 THEN achievements END
        FROM mode_players WHERE mode='pve' AND aid=?1",[aid],|r|{
          let raw=r.get_ref(2)?.as_str().ok().and_then(stats_json::decode);
          let ids=r.get_ref(3)?.as_str().ok().and_then(|s|serde_json::from_str::<Vec<String>>(s).ok());
          let (Some(stats),Some(ids))=(raw,ids)else{return Err(rusqlite::Error::InvalidQuery);};
          if !stats.get("nickname").is_some_and(Value::is_string) {return Err(rusqlite::Error::InvalidQuery);}
          Ok(StoredPve{revision:r.get(0)?,fetched_at:r.get(1)?,stats:Value::Object(stats),ids})
    }).optional()
}
pub(crate) fn load(path: &Path, aid: i64) -> rusqlite::Result<Option<StoredPve>> {
    read(&open(path, false)?, aid)
}
pub(crate) fn other_mode_summary(path: &Path, aid: i64) -> Option<Value> {
    let db = open(path, false).ok()?;
    for sql in [
        "SELECT nickname,side,prestige FROM players WHERE aid=?1",
        "SELECT nickname,side,prestige FROM mode_players WHERE mode='arena' AND aid=?1",
    ] {
        let row = db
            .query_row(sql, [aid], |r| {
                let nickname = r
                    .get_ref(0)?
                    .as_str()
                    .ok()
                    .filter(|n| !crate::config::trim(n).is_empty());
                let side = r
                    .get_ref(1)?
                    .as_str()
                    .ok()
                    .filter(|n| !crate::config::trim(n).is_empty());
                let prestige = match r.get_ref(2)? {
                    rusqlite::types::ValueRef::Real(n) => Some(n),
                    rusqlite::types::ValueRef::Integer(n) => Some(n as f64),
                    rusqlite::types::ValueRef::Text(s) => {
                        std::str::from_utf8(s).ok().and_then(crate::arena::number)
                    }
                    _ => None,
                }
                .filter(|n| n.is_finite());
                Ok(nickname.map(|n| {
                    let mut summary = json!({"nickname":n});
                    if let Some(side) = side {
                        summary["side"] = json!(side);
                    }
                    if let Some(prestige) = prestige {
                        summary["prestige"] = json!(prestige);
                    }
                    summary
                }))
            })
            .optional()
            .ok()
            .flatten()
            .flatten();
        if row.is_some() {
            return row;
        }
    }
    None
}
fn axis(center: f64, precision: f64, percent: f64) -> (f64, f64) {
    let epsilon = 1e-9 * center.abs().max(1.0);
    (
        ((center * (1.0 - percent) + epsilon) * precision)
            .floor()
            .max(0.0)
            / precision,
        ((center * (1.0 + percent) - epsilon) * precision).ceil() / precision,
    )
}
fn bounds(h: f64, r: f64, percent: f64) -> [f64; 4] {
    let (a, b) = axis(h, 10.0, percent);
    let (c, d) = axis(r, 1.0, percent);
    [a, b, c, d]
}
fn aggregate(db: &Connection, aid: i64, range: Option<[f64; 4]>) -> rusqlite::Result<Value> {
    let columns = METRICS
        .iter()
        .map(|col| {
            format!(
                "COUNT(CASE WHEN {col}>0 THEN 1 END),
        AVG(CASE WHEN {col}>0 THEN {col} END), AVG(CASE WHEN {col}>0 THEN {col}*{col} END)"
            )
        })
        .collect::<Vec<_>>()
        .join(",");
    let restriction = if range.is_some() {
        format!(" AND {RANGE}")
    } else {
        String::new()
    };
    let sql = format!(
        "SELECT COUNT(*),{columns} FROM mode_players p WHERE {POP} AND {EXCLUDED}{restriction}"
    );
    let mut statement = db.prepare_cached(&sql)?;
    let row = |r: &rusqlite::Row<'_>| {
        let mut metrics = serde_json::Map::new();
        for (i, key) in METRICS.iter().enumerate() {
            let col = 1 + 3 * i;
            let n = r.get::<_, i64>(col)?;
            let mean = r.get::<_, Option<f64>>(col + 1)?.unwrap_or(0.0);
            let square = r.get::<_, Option<f64>>(col + 2)?.unwrap_or(0.0);
            metrics.insert(
                (*key).to_owned(),
                json!({"n":n,"mean":mean,"std":(square-mean*mean).max(0.0).sqrt()}),
            );
        }
        Ok(json!({"n":r.get::<_,i64>(0)?,"metrics":metrics}))
    };
    if let Some([a, b, c, d]) = range {
        statement.query_row(params![aid, a, b, c, d], row)
    } else {
        statement.query_row([aid], row)
    }
}
fn baseline(db: &Connection, aid: i64, stats: &Value) -> rusqlite::Result<Value> {
    let h = scalar(&stats["hoursPlayed"]).filter(|n| *n > 0.0);
    let r = scalar(&stats["pmcRaids"]).filter(|n| *n > 0.0);
    let (Some(h), Some(r)) = (h, r) else {
        return Ok(Value::Null);
    };
    if stats["pvpStatsKnown"] == false {
        return Ok(Value::Null);
    }
    // Match the Node selector: preliminary coverage counts include tombstones;
    // if their exclusion leaves too small a chosen window, use population.
    let [a, b, c, d] = bounds(h, r, 0.10);
    let [e, f, g, j] = bounds(h, r, 0.15);
    let [k, l, m, n] = bounds(h, r, 0.20);
    let [q, s, t, u] = bounds(h, r, 0.30);
    let coverage=db.query_row(&format!("SELECT
      SUM(CASE WHEN hours>=?6 AND hours<=?7 AND pmc_raids>=?8 AND pmc_raids<=?9 THEN 1 ELSE 0 END),
      SUM(CASE WHEN hours>=?10 AND hours<=?11 AND pmc_raids>=?12 AND pmc_raids<=?13 THEN 1 ELSE 0 END),
      SUM(CASE WHEN hours>=?14 AND hours<=?15 AND pmc_raids>=?16 AND pmc_raids<=?17 THEN 1 ELSE 0 END),COUNT(*)
      FROM mode_players WHERE {POP} AND {RANGE}"),params![aid,q,s,t,u,a,b,c,d,e,f,g,j,k,l,m,n],|row|Ok([
        row.get::<_,Option<i64>>(0)?.unwrap_or(0),row.get::<_,Option<i64>>(1)?.unwrap_or(0),
        row.get::<_,Option<i64>>(2)?.unwrap_or(0),row.get::<_,i64>(3)?
      ]))?;
    let selected = coverage
        .into_iter()
        .zip([[a, b, c, d], [e, f, g, j], [k, l, m, n], [q, s, t, u]])
        .find_map(|(count, bounds)| (count >= TARGET).then_some(bounds));
    if let Some(bounds) = selected {
        let actual = aggregate(db, aid, Some(bounds))?;
        if actual["n"].as_i64().is_some_and(|n| n >= TARGET) {
            return Ok(actual);
        }
    }
    aggregate(db, aid, None)
}
fn achievements(db: &Connection, ids: &[String]) -> rusqlite::Result<Value> {
    let exists=db.query_row("SELECT 1 FROM sqlite_schema WHERE name='achievement_baseline_publications' AND type='table'",[],|_|Ok(true))
        .optional()?.unwrap_or(false);
    if !exists {
        return Ok(Value::Null);
    }
    let recorded=db.query_row("SELECT generation,generated_at,total,achievements_json
      FROM achievement_baseline_publications WHERE mode='pve' AND length(CAST(achievements_json AS BLOB))<=1048576",[],|row|{
        let entries=serde_json::from_str::<Value>(row.get_ref(3)?.as_str().unwrap_or_default()).unwrap_or_default();
        let data=json!({"mode":"pve","generation":row.get::<_,i64>(0)?,
            "generated_at":row.get::<_,i64>(1)?,"total":row.get::<_,f64>(2)?,"achievements":entries});
        Ok(crate::achievements::parse_published(&data,now_ms()))
    }).optional()?.flatten();
    let Some(published) = recorded else {
        return Ok(Value::Null);
    };
    Ok(json!({"ownedIds":ids,"stats":published["rows"]}))
}
pub(crate) fn evaluate(
    players: &Path,
    admin: &Path,
    aid: i64,
    at: i64,
    write: bool,
) -> rusqlite::Result<Value> {
    let mut source = open(players, false)?;
    let tx = source.transaction()?;
    let Some(profile) = read(&tx, aid)? else {
        return Ok(json!({"state":"missing","published":false,"risk":null}));
    };
    let baseline = baseline(&tx, aid, &profile.stats)?;
    let awards = achievements(&tx, &profile.ids)?;
    tx.commit()?;
    let out = nonregular_risk::evaluate("pve", &profile.stats, &baseline, &awards);
    if !write {
        return Ok(json!({"state":"evaluated","published":false,"risk":out}));
    }
    if load(players, aid)?.as_ref() != Some(&profile) {
        return Ok(json!({"state":"changed","published":false,"risk":null}));
    }
    let updated = positive(&profile.stats["profileUpdatedAt"])
        .filter(|n| *n == profile.revision)
        .ok_or(rusqlite::Error::InvalidQuery)?;
    let mut admin = open(admin, true)?;
    let write = admin.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let n = out["sampleN"]
        .as_f64()
        .ok_or(rusqlite::Error::InvalidQuery)?;
    let saved=write.execute("INSERT INTO risk_evaluations
        (aid,mode,cycle_id,score,tier,factors_json,score_version,profile_updated_at,evaluated_at,sample_n,confidence,
         freshness_at,availability,profile_parser_version) VALUES (?1,'pve','persistent',?2,?3,?4,2,?5,?6,?7,?8,?6,NULL,NULL)
        ON CONFLICT(aid,mode,cycle_id) DO UPDATE SET score=excluded.score,tier=excluded.tier,factors_json=excluded.factors_json,
         score_version=excluded.score_version,profile_updated_at=excluded.profile_updated_at,evaluated_at=excluded.evaluated_at,
         sample_n=excluded.sample_n,confidence=excluded.confidence,freshness_at=excluded.freshness_at,availability=NULL,profile_parser_version=NULL
        WHERE excluded.profile_updated_at>risk_evaluations.profile_updated_at OR
         (excluded.profile_updated_at=risk_evaluations.profile_updated_at AND excluded.score_version>=risk_evaluations.score_version
          AND excluded.evaluated_at>=risk_evaluations.evaluated_at)",
        params![aid,out["score"].as_f64().map(|n|n as i64),out["tier"].as_str(),out["factors"].to_string(),updated,at,n as i64,(n/30.0).min(1.0)])?>0;
    write.commit()?;
    Ok(json!({"state":if saved{"published"}else{"retained"},"published":saved,"risk":out}))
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
            .filter(|v| (1..=MAX_SAFE).contains(v))
    };
    let args = match args.as_slice() {
        [aid] => arg(aid).map(|aid| (aid, now_ms())),
        [aid, at] => arg(aid).zip(arg(at)),
        _ => None,
    };
    let Some((aid, at)) = args else {
        eprintln!("usage: tarkov-backend refresh-pve-risk AID [EVALUATED_AT] [--publish]");
        return 2;
    };
    let players = configured_path(&["SQLITE_PATH"], "/data/players.db");
    let admin = configured_path(&["ADMIN_ANALYTICS_SQLITE_PATH"], "/data/admin-analytics.db");
    match evaluate(&players, &admin, aid, at, write) {
        Ok(value) => {
            crate::log_json(&value);
            0
        }
        Err(error) => {
            eprintln!(
                "PvE risk source/publication unavailable: {:?}",
                error.sqlite_error_code()
            );
            1
        }
    }
}
