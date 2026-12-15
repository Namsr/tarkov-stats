//! Optional native publication of display-only Arena risk. The canonical
//! moderation and ban tables are never opened here.
use crate::{arena, compute::Worker, now_ms, tracked_pve_http::configured_path};
use rusqlite::{Connection, OpenFlags, OptionalExtension, TransactionBehavior, params};
use serde_json::{Value, json};
use std::{path::Path, time::Duration};

const MAX_SAFE: i64 = 9_007_199_254_740_991;
pub(crate) const CALCULATION_VERSION: i64 = 4;
fn integer(value: &Value) -> Option<i64> {
    let number = value.as_f64()?;
    ((1. ..=MAX_SAFE as f64).contains(&number) && number.fract() == 0.).then_some(number as i64)
}
pub(crate) fn valid(value: &Value, args: &Value) -> bool {
    value.is_null()
        || (integer(&value["aid"]) == integer(&args[0])
            && integer(&value["freshness"]["evaluatedAt"]) == integer(&args[1])
            && integer(&args[0]).is_some()
            && integer(&args[1]).is_some()
            && integer(&value["version"]["parser"]) == Some(arena::PARSER_VERSION as i64)
            && integer(&value["version"]["calculation"]) == Some(CALCULATION_VERSION)
            && value["modes"]
                .as_array()
                .is_some_and(|modes| modes.len() == arena::MODES.len())
            && value["overall"].is_object())
}
pub(crate) fn publish(path: &Path, risk: &Value) -> rusqlite::Result<bool> {
    let aid = integer(&risk["aid"]).ok_or(rusqlite::Error::InvalidQuery)?;
    let upstream = integer(&risk["version"]["upstream"]).ok_or(rusqlite::Error::InvalidQuery)?;
    let parser = integer(&risk["version"]["parser"]).ok_or(rusqlite::Error::InvalidQuery)?;
    let at = integer(&risk["freshness"]["evaluatedAt"]).ok_or(rusqlite::Error::InvalidQuery)?;
    let mut db = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    db.busy_timeout(Duration::from_millis(250))?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let live=tx.query_row("SELECT upstream_version,parser_version FROM arena_mode_stats s
      WHERE s.aid=?1 AND s.arena_mode='overall' AND NOT EXISTS(SELECT 1 FROM excluded_players e WHERE e.aid=s.aid)",
      [aid],|r|Ok((r.get::<_,i64>(0)?,r.get::<_,i64>(1)?))).optional()?;
    if live != Some((upstream, parser)) {
        return Ok(false);
    }
    let written=tx.execute("INSERT INTO arena_risk_evaluations(aid,upstream_version,parser_version,evaluated_at,risk_json)
      VALUES(?1,?2,?3,?4,?5) ON CONFLICT(aid) DO UPDATE SET upstream_version=excluded.upstream_version,
      parser_version=excluded.parser_version,evaluated_at=excluded.evaluated_at,risk_json=excluded.risk_json
      WHERE excluded.upstream_version>arena_risk_evaluations.upstream_version
      OR (excluded.upstream_version=arena_risk_evaluations.upstream_version AND (
      excluded.parser_version>arena_risk_evaluations.parser_version OR
      (excluded.parser_version=arena_risk_evaluations.parser_version AND excluded.evaluated_at>=arena_risk_evaluations.evaluated_at)))",
      params![aid,upstream,parser,at,risk.to_string()])?>0;
    tx.commit()?;
    Ok(written)
}
async fn refresh(aid: i64, at: i64) -> Result<Value, String> {
    let worker = Worker::start()?;
    let result = worker
        .compute(json!({"kind":"arena_risk","args":[aid,at]}))
        .await;
    worker.stop().await;
    let value = result.map_err(|error| error.message)?.value;
    if value.is_null() {
        return Ok(json!({"published":false,"risk":null}));
    }
    let path = configured_path(&["SQLITE_PATH"], "/data/players.db");
    let published = tokio::task::spawn_blocking(move || {
        publish(&path, &value).map(|p| json!({"published":p,"risk":value}))
    })
    .await
    .map_err(|_| "Arena risk persistence stopped")?
    .map_err(|error| error.to_string())?;
    Ok(published)
}
pub(crate) fn run() -> i32 {
    let args = std::env::args_os().skip(2).collect::<Vec<_>>();
    let positive = |raw: &std::ffi::OsStr| {
        raw.to_str()?
            .parse::<i64>()
            .ok()
            .filter(|n| (1..=MAX_SAFE).contains(n))
    };
    let input = match args.as_slice() {
        [aid] => positive(aid).map(|aid| (aid, now_ms())),
        [aid, at] => positive(aid).zip(positive(at)),
        _ => None,
    };
    let Some((aid, at)) = input else {
        eprintln!("usage: tarkov-backend refresh-arena-risk AID [EVALUATED_AT]");
        return 2;
    };
    let result = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .map_err(|error| error.to_string())
        .and_then(|runtime| runtime.block_on(refresh(aid, at)));
    match result {
        Ok(value) => {
            crate::log_json(&value);
            0
        }
        Err(error) => {
            eprintln!("native Arena risk unavailable: {error}");
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn version_and_exclusion_are_rechecked_before_writing_risk() {
        let path = std::env::temp_dir().join(format!(
            "tarkov-native-arena-risk-{}-{}.db",
            std::process::id(),
            now_ms()
        ));
        let db = Connection::open(&path).unwrap();
        db.execute_batch("CREATE TABLE arena_mode_stats(aid INTEGER,arena_mode TEXT,upstream_version INTEGER,parser_version INTEGER);
          CREATE TABLE excluded_players(aid INTEGER PRIMARY KEY);
          CREATE TABLE arena_risk_evaluations(aid INTEGER PRIMARY KEY,upstream_version INTEGER,parser_version INTEGER,evaluated_at INTEGER,risk_json TEXT);
          INSERT INTO arena_mode_stats VALUES(10,'overall',100,5)").unwrap();
        let data =
            json!({"aid":10,"version":{"upstream":100,"parser":5},"freshness":{"evaluatedAt":200}});
        assert!(publish(&path, &data).unwrap());
        db.execute("UPDATE arena_mode_stats SET upstream_version=101", [])
            .unwrap();
        assert!(!publish(&path, &data).unwrap());
        db.execute("UPDATE arena_mode_stats SET upstream_version=100", [])
            .unwrap();
        db.execute("INSERT INTO excluded_players VALUES (10)", [])
            .unwrap();
        assert!(!publish(&path, &data).unwrap());
        let published: String = db
            .query_row("SELECT risk_json FROM arena_risk_evaluations", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(serde_json::from_str::<Value>(&published).unwrap(), data);
        drop(db);
        std::fs::remove_file(path).unwrap();
    }
}
