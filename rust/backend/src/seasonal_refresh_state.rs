use crate::{config, now_ms, tarkov_profile_parser};
use rusqlite::{Connection, OpenFlags, OptionalExtension, TransactionBehavior, params};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{collections::BTreeMap, env, error::Error, io::Read, path::Path, time::Duration};

type Result<T> = std::result::Result<T, Box<dyn Error>>;
const MAX: i64 = 9_007_199_254_740_991;
const MAX_INPUT: u64 = 512 * 1024;
const SCHEMA:&str="
CREATE TABLE IF NOT EXISTS seasonal_progression_refresh_runs (
 id INTEGER PRIMARY KEY AUTOINCREMENT,cycle_id TEXT NOT NULL,owner TEXT NOT NULL,
 state TEXT NOT NULL CHECK(state IN('running','completed')),started_at INTEGER NOT NULL,
 updated_at INTEGER NOT NULL,finished_at INTEGER);
CREATE UNIQUE INDEX IF NOT EXISTS idx_seasonal_refresh_active_owner
 ON seasonal_progression_refresh_runs(cycle_id,owner) WHERE state='running';
CREATE TABLE IF NOT EXISTS seasonal_progression_refresh_candidates(
 id INTEGER PRIMARY KEY AUTOINCREMENT,run_id INTEGER NOT NULL REFERENCES seasonal_progression_refresh_runs(id) ON DELETE CASCADE,
 cycle_id TEXT NOT NULL,aid INTEGER NOT NULL,latest_captured_at INTEGER NOT NULL,
 state TEXT NOT NULL CHECK(state IN('queued','leased','completed','skipped','not_found')),
 lease_owner TEXT,leased_until INTEGER,attempts INTEGER NOT NULL DEFAULT 0,outcome TEXT,updated_at INTEGER NOT NULL,
 UNIQUE(run_id,aid));
CREATE INDEX IF NOT EXISTS idx_seasonal_refresh_claim
 ON seasonal_progression_refresh_candidates(run_id,state,latest_captured_at,aid,leased_until);";
pub(crate) fn open(path: &Path, write: bool) -> rusqlite::Result<Connection> {
    let flag = if write {
        OpenFlags::SQLITE_OPEN_READ_WRITE
    } else {
        OpenFlags::SQLITE_OPEN_READ_ONLY
    };
    let db = Connection::open_with_flags(path, flag | OpenFlags::SQLITE_OPEN_NO_MUTEX)?;
    db.busy_timeout(Duration::from_millis(250))?;
    if write {
        db.pragma_update(None, "foreign_keys", true)?;
        db.execute_batch(SCHEMA)?;
    }
    Ok(db)
}
pub(crate) fn checked_owner(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 128
        && s.bytes()
            .enumerate()
            .all(|(i, b)| b.is_ascii_alphanumeric() || i > 0 && b"._-".contains(&b))
}
pub(crate) fn positive(v: &Value) -> Option<i64> {
    tarkov_profile_parser::number(v)
        .filter(|n| n.fract() == 0.0 && (1.0..=MAX as f64).contains(n))
        .map(|n| n as i64)
}
fn run_info(db: &Connection, id: i64) -> Result<Value> {
    let row = db.query_row(
        "SELECT json_object('id',id,'cycleId',cycle_id,'owner',owner,'state',state,
           'startedAt',started_at,'updatedAt',updated_at,'finishedAt',finished_at)
       FROM seasonal_progression_refresh_runs WHERE id=?1",
        [id],
        |r| r.get::<_, String>(0),
    )?;
    Ok(serde_json::from_str(&row)?)
}
fn candidate_info(db: &Connection, id: i64) -> Result<Value> {
    let row = db.query_row(
        "SELECT json_object('id',id,'cycleId',cycle_id,'aid',aid,
        'latestCapturedAt',latest_captured_at,'state',state,'attempts',attempts)
       FROM seasonal_progression_refresh_candidates WHERE id=?1",
        [id],
        |r| r.get::<_, String>(0),
    )?;
    Ok(serde_json::from_str(&row)?)
}
fn active_run(db: &Connection, cycle: &str, owner: &str, at: i64) -> rusqlite::Result<(i64, bool)> {
    let run = db
        .query_row(
            "SELECT id FROM seasonal_progression_refresh_runs
      WHERE cycle_id=?1 AND owner=?2 AND state='running' ORDER BY id DESC LIMIT 1",
            params![cycle, owner],
            |r| r.get::<_, i64>(0),
        )
        .optional()?;
    if let Some(id) = run {
        return Ok((id, true));
    }
    db.execute(
        "INSERT INTO seasonal_progression_refresh_runs(cycle_id,owner,state,started_at,updated_at)
       VALUES(?1,?2,'running',?3,?3)",
        params![cycle, owner, at],
    )?;
    Ok((db.last_insert_rowid(), false))
}
pub(crate) fn normalized(value: &Value) -> std::result::Result<Vec<(i64, i64)>, &'static str> {
    let candidates = value
        .as_array()
        .filter(|a| !a.is_empty())
        .ok_or("Seasonal refresh candidate list is empty")?;
    if candidates.len() > 500 {
        return Err("Seasonal refresh candidate list is too large");
    }
    let mut by_id = BTreeMap::<i64, i64>::new();
    for c in candidates {
        let Some((aid, updated)) = positive(&c["aid"]).zip(positive(&c["updatedAt"])) else {
            return Err("invalid Seasonal refresh candidate");
        };
        by_id
            .entry(aid)
            .and_modify(|v| *v = (*v).max(updated))
            .or_insert(updated);
    }
    let mut rows = by_id.into_iter().collect::<Vec<_>>();
    rows.sort_unstable_by_key(|(aid, at)| (*at, *aid));
    Ok(rows)
}
pub(crate) fn restart(
    db: &mut Connection,
    cycle: &str,
    owner: &str,
    candidates: &[(i64, i64)],
    at: i64,
) -> Result<Value> {
    if !checked_owner(owner) {
        return Err("invalid owner".into());
    }
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let (run, resumed) = active_run(&tx, cycle, owner, at)?;
    if resumed {
        tx.execute("UPDATE seasonal_progression_refresh_runs SET started_at=?1,updated_at=?1,finished_at=NULL WHERE id=?2",params![at,run])?;
    }
    tx.execute(
        "DELETE FROM seasonal_progression_refresh_candidates WHERE run_id=?1",
        [run],
    )?;
    let mut stmt=tx.prepare("INSERT INTO seasonal_progression_refresh_candidates
        (run_id,cycle_id,aid,latest_captured_at,state,updated_at)
        SELECT ?1,?2,?3,?4,'queued',?5 WHERE NOT EXISTS(SELECT 1 FROM excluded_players WHERE aid=?3)
        AND NOT EXISTS(SELECT 1 FROM player_profiles WHERE mode='seasonal' AND cycle_id=?2 AND aid=?3 AND confirmed_banned=1)")?;
    let mut count = 0;
    for (aid, version) in candidates {
        count += stmt.execute(params![run, cycle, aid, version, at])?;
    }
    drop(stmt);
    let stat = json!({"run":run_info(&tx,run)?,"requested":candidates.len(),"accepted":count,"excluded":candidates.len()-count});
    tx.commit()?;
    Ok(stat)
}
fn remaining(db: &Connection, run: i64) -> rusqlite::Result<i64> {
    db.query_row(
        "SELECT COUNT(*) FROM seasonal_progression_refresh_candidates WHERE run_id=?1
       AND state IN('queued','leased')",
        [run],
        |r| r.get(0),
    )
}
pub(crate) fn claim(db: &mut Connection, cycle: &str, owner: &str, at: i64) -> Result<Value> {
    if !checked_owner(owner) {
        return Err("invalid owner".into());
    }
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let (run, resumed) = active_run(&tx, cycle, owner, at)?;
    if !resumed {
        tx.execute(
            "INSERT INTO seasonal_progression_refresh_candidates
           (run_id,cycle_id,aid,latest_captured_at,state,updated_at)
           SELECT ?1,s.cycle_id,s.aid,MAX(s.captured_at),'queued',?2 FROM progression_snapshots s
           LEFT JOIN player_profiles p ON p.mode=s.mode AND p.cycle_id=s.cycle_id AND p.aid=s.aid
           WHERE s.mode='seasonal' AND s.cycle_id=?3 AND COALESCE(p.confirmed_banned,0)=0
           AND NOT EXISTS(SELECT 1 FROM excluded_players e WHERE e.aid=s.aid)
           GROUP BY s.cycle_id,s.aid ORDER BY MAX(s.captured_at),s.aid",
            params![run, at, cycle],
        )?;
    }
    let candidate = tx
        .query_row(
            "SELECT id FROM seasonal_progression_refresh_candidates
        WHERE run_id=?1 AND (state='queued' OR (state='leased' AND leased_until<=?2))
        ORDER BY latest_captured_at,aid LIMIT 1",
            params![run, at],
            |r| r.get::<_, i64>(0),
        )
        .optional()?;
    let result = if let Some(candidate) = candidate {
        tx.execute(
            "UPDATE seasonal_progression_refresh_candidates SET state='leased',lease_owner=?2,
           leased_until=?3,attempts=attempts+1,updated_at=?4 WHERE id=?1",
            params![candidate, owner, at + 600_000, at],
        )?;
        tx.execute(
            "UPDATE seasonal_progression_refresh_runs SET updated_at=?1 WHERE id=?2",
            params![at, run],
        )?;
        json!({"run":run_info(&tx,run)?,"candidate":candidate_info(&tx,candidate)?,"remaining":remaining(&tx,run)?})
    } else {
        let retry = tx.query_row(
            "SELECT MIN(leased_until) FROM seasonal_progression_refresh_candidates
         WHERE run_id=?1 AND state='leased' AND leased_until>?2",
            params![run, at],
            |r| r.get::<_, Option<i64>>(0),
        )?;
        if let Some(retry) = retry {
            json!({"run":run_info(&tx,run)?,"candidate":null,"retryAt":retry,"remaining":remaining(&tx,run)?})
        } else {
            tx.execute("UPDATE seasonal_progression_refresh_runs SET state='completed',updated_at=?1,finished_at=?1 WHERE id=?2",params![at,run])?;
            json!({"run":run_info(&tx,run)?,"candidate":null,"remaining":0})
        }
    };
    tx.commit()?;
    Ok(result)
}
pub(crate) struct Key {
    pub(crate) run: i64,
    pub(crate) candidate: i64,
    pub(crate) aid: i64,
}
pub(crate) fn active(
    db: &Connection,
    cycle: &str,
    owner: &str,
    key: &Key,
    at: i64,
) -> rusqlite::Result<bool> {
    db.query_row("SELECT EXISTS(SELECT 1 FROM seasonal_progression_refresh_candidates c
       JOIN seasonal_progression_refresh_runs r ON r.id=c.run_id
       WHERE r.id=?1 AND r.cycle_id=?2 AND r.owner=?3 AND r.state='running'
       AND c.id=?4 AND c.aid=?5 AND c.cycle_id=?2 AND c.state='leased' AND c.lease_owner=?3 AND c.leased_until>?6)",
       params![key.run,cycle,owner,key.candidate,key.aid,at],|r|r.get(0))
}
pub(crate) fn release(
    db: &mut Connection,
    cycle: &str,
    owner: &str,
    key: &Key,
    at: i64,
) -> Result<Value> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let released = tx.execute(
        "UPDATE seasonal_progression_refresh_candidates
       SET state='queued',outcome=NULL,lease_owner=NULL,leased_until=NULL,updated_at=?6
       WHERE run_id=?1 AND cycle_id=?2 AND lease_owner=?3 AND id=?4 AND aid=?5 AND state='leased'",
        params![key.run, cycle, owner, key.candidate, key.aid, at],
    )? == 1;
    if released {
        tx.execute(
            "UPDATE seasonal_progression_refresh_runs SET updated_at=?1 WHERE id=?2",
            params![at, key.run],
        )?;
    }
    tx.commit()?;
    Ok(json!({"released":released}))
}
pub(crate) fn settle_locked(
    db: &Connection,
    cycle: &str,
    owner: &str,
    key: &Key,
    outcome: &str,
    at: i64,
) -> Result<Option<Value>> {
    if !matches!(outcome, "completed" | "skipped" | "not_found") {
        return Err("invalid outcome".into());
    }
    if !active(db, cycle, owner, key, at)? {
        return Ok(None);
    }
    db.execute(
        "UPDATE seasonal_progression_refresh_candidates
       SET state=?1,outcome=?1,lease_owner=NULL,leased_until=NULL,updated_at=?2 WHERE id=?3",
        params![outcome, at, key.candidate],
    )?;
    db.execute(
        "UPDATE seasonal_progression_refresh_runs SET updated_at=?1 WHERE id=?2",
        params![at, key.run],
    )?;
    Ok(Some(json!({"state":outcome})))
}
pub(crate) fn settle(
    db: &mut Connection,
    cycle: &str,
    owner: &str,
    key: &Key,
    outcome: &str,
    at: i64,
) -> Result<Option<Value>> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let result = settle_locked(&tx, cycle, owner, key, outcome, at)?;
    tx.commit()?;
    Ok(result)
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Job {
    action: String,
    cycle_id: String,
    owner: String,
    observed_at: Option<i64>,
    run_id: Option<i64>,
    candidate_id: Option<i64>,
    aid: Option<i64>,
    outcome: Option<String>,
    #[serde(default)]
    candidates: Value,
}
fn job(path: &Path) -> Result<Value> {
    let mut raw = Vec::new();
    std::io::stdin()
        .lock()
        .take(MAX_INPUT + 1)
        .read_to_end(&mut raw)?;
    if raw.len() as u64 > MAX_INPUT {
        return Err("Seasonal refresh envelope exceeds size limit".into());
    }
    let options: Job = serde_json::from_slice(&raw)?;
    let cycle = config::cycle(&options.cycle_id)
        .filter(|s| s == &options.cycle_id)
        .ok_or("invalid cycleId")?;
    if !checked_owner(&options.owner) {
        return Err("invalid owner".into());
    }
    let at = options.observed_at.unwrap_or_else(now_ms);
    if !(1..=MAX).contains(&at) {
        return Err("invalid observedAt".into());
    }
    let owner = &options.owner;
    let mut db = open(path, true)?;
    match options.action.as_str() {
        "claim" => claim(&mut db, &cycle, owner, at),
        "restart" => restart(
            &mut db,
            &cycle,
            owner,
            &normalized(&options.candidates)?,
            at,
        ),
        "release" | "outcome" | "lease" => {
            let integer = |n: Option<i64>| {
                n.filter(|v| (1..=MAX).contains(v))
                    .ok_or("invalid lease key")
            };
            let key = Key {
                run: integer(options.run_id)?,
                candidate: integer(options.candidate_id)?,
                aid: integer(options.aid)?,
            };
            match options.action.as_str() {
                "lease" => Ok(json!({"active":active(&db,&cycle,owner,&key,at)?})),
                "release" => release(&mut db, &cycle, owner, &key, at),
                _ => Ok(settle(
                    &mut db,
                    &cycle,
                    owner,
                    &key,
                    options.outcome.as_deref().ok_or("missing outcome")?,
                    at,
                )?
                .unwrap_or_else(|| json!({"error":"Active Seasonal refresh lease not found"}))),
            }
        }
        _ => Err("unsupported Seasonal refresh action".into()),
    }
}
pub(crate) fn run() -> i32 {
    let args = env::args_os().skip(2).collect::<Vec<_>>();
    let [path] = args.as_slice() else {
        eprintln!("usage: tarkov-backend manage-seasonal-refresh PROGRESSION < job.json");
        return 2;
    };
    match job(Path::new(path)) {
        Ok(report) => {
            crate::log_json(&report);
            0
        }
        Err(e) => {
            eprintln!("Seasonal refresh queue failed: {e}");
            1
        }
    }
}
