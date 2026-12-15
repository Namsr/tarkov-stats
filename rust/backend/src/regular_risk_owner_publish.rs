//! Rebuild the saved Regular achievement-owner index and cache revisions atomically.
use rusqlite::{
    Connection, OpenFlags, OptionalExtension, Transaction, TransactionBehavior, params,
};
use serde_json::{Value, json};
use std::{path::Path, time::Duration};

const OWNER_TABLE: &str = "regular_risk_achievement_owners";
const REVISION_TABLE: &str = "regular_risk_owner_revisions";
const SCHEMA:&str="
CREATE TABLE IF NOT EXISTS regular_risk_achievement_owners(
    aid INTEGER NOT NULL,ach_id TEXT NOT NULL,hours REAL NOT NULL,PRIMARY KEY(aid,ach_id));
CREATE INDEX IF NOT EXISTS idx_regular_risk_achievement_hours ON regular_risk_achievement_owners(ach_id,hours,aid);
CREATE TABLE IF NOT EXISTS regular_risk_reference_state(
    id INTEGER PRIMARY KEY CHECK(id=1),generated_at INTEGER NOT NULL,total INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS regular_risk_owner_revisions(
    ach_id TEXT PRIMARY KEY NOT NULL,revision INTEGER NOT NULL) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS idx_players_risk_identity ON players(aid);
";
const REBUILD:&str="DELETE FROM regular_risk_achievement_owners;
INSERT OR IGNORE INTO regular_risk_achievement_owners(aid,ach_id,hours)
SELECT p.aid,j.value,p.hours FROM players p,json_each(CASE WHEN json_valid(p.achievements) THEN p.achievements ELSE '[]' END) j
WHERE p.hours>0 AND p.hours<1e100 AND j.type='text' AND length(j.value)>0
AND NOT EXISTS(SELECT 1 FROM excluded_players e WHERE e.aid=p.aid);";
type Failure = Box<dyn std::error::Error>;

fn trigger(table: &str, columns: &[&str], event: &str) -> (String, String) {
    let name = format!("risk_owner_revisions_{table}_{event}");
    let field = if table == OWNER_TABLE {
        "ach_id"
    } else {
        "aid"
    };
    let affected = match event {
        "insert" => format!("NEW.{field}"),
        "delete" => format!("OLD.{field}"),
        _ => format!("OLD.{field}, NEW.{field}"),
    };
    let select = if table == OWNER_TABLE {
        if event == "update" {
            "SELECT OLD.ach_id, 1 WHERE 1 UNION ALL SELECT NEW.ach_id, 1 WHERE OLD.ach_id IS NOT NEW.ach_id".into()
        } else {
            format!("SELECT {affected}, 1 WHERE 1")
        }
    } else {
        format!("SELECT DISTINCT ach_id, 1 FROM {OWNER_TABLE} WHERE aid IN ({affected})")
    };
    let when = if event == "update" {
        format!(
            "WHEN {}",
            columns
                .iter()
                .map(|c| format!("OLD.{c} IS NOT NEW.{c}"))
                .collect::<Vec<_>>()
                .join(" OR ")
        )
    } else {
        String::new()
    };
    let ddl = format!(
        "CREATE TRIGGER IF NOT EXISTS {name}\nAFTER {verb} ON {table}
{when}
BEGIN
  INSERT INTO {REVISION_TABLE}(ach_id, revision) {select}
    ON CONFLICT(ach_id) DO UPDATE SET revision = revision + 1;
END;",
        verb = event.to_uppercase()
    );
    (name, ddl)
}
fn normalized(ddl: &str) -> String {
    ddl.split_ascii_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .replacen(" IF NOT EXISTS ", " ", 1)
        .trim_end_matches(';')
        .to_owned()
}
fn ensure(tx: &Transaction<'_>, name: &str, ddl: &str) -> Result<(), Failure> {
    let current = tx
        .query_row(
            "SELECT sql FROM sqlite_schema WHERE type='trigger' AND name=?1",
            [name],
            |r| r.get::<_, String>(0),
        )
        .optional()?;
    if current
        .as_deref()
        .is_some_and(|sql| normalized(sql) == normalized(ddl))
    {
        return Ok(());
    }
    if current.is_some() {
        tx.execute_batch(&format!("DROP TRIGGER {name}"))?;
    }
    tx.execute_batch(ddl)?;
    Ok(())
}
pub(super) fn stage(tx: &Transaction<'_>, now: i64) -> Result<Value, Failure> {
    tx.execute_batch(SCHEMA)?;
    let mut after = Vec::new();
    for (table, cols) in [
        (OWNER_TABLE, &["aid", "ach_id", "hours"][..]),
        ("players", &["aid"][..]),
        ("excluded_players", &["aid"][..]),
    ] {
        for event in ["insert", "update", "delete"] {
            let (name, ddl) = trigger(table, cols, event);
            if table == OWNER_TABLE && event != "update" {
                // Invalidate all summaries through the SQLite schema generation
                // without ticking the per-achievement journal for every owner.
                tx.execute_batch(&format!("DROP TRIGGER IF EXISTS {name}"))?;
                after.push(ddl);
            } else {
                ensure(tx, &name, &ddl)?;
            }
        }
    }
    tx.execute_batch(REBUILD)?;
    for ddl in after {
        tx.execute_batch(&ddl)?;
    }
    let total=tx.query_row("SELECT COUNT(*) FROM players p WHERE NOT EXISTS(SELECT 1 FROM excluded_players e WHERE e.aid=p.aid)",
        [],|r|r.get::<_,i64>(0))?;
    let owners = tx.query_row(
        "SELECT COUNT(*) FROM regular_risk_achievement_owners",
        [],
        |r| r.get::<_, i64>(0),
    )?;
    tx.execute(
        "INSERT INTO regular_risk_reference_state(id,generated_at,total) VALUES (1,?1,?2)
        ON CONFLICT(id) DO UPDATE SET generated_at=excluded.generated_at,total=excluded.total",
        params![now, total],
    )?;
    Ok(json!({"mode":"regular","generatedAt":now,"total":total,"owners":owners}))
}
pub(super) fn publish(path: &Path) -> Result<Value, Failure> {
    if !path.is_file() {
        return Err("Regular risk owners require an existing players SQLite database".into());
    }
    let mut db = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    db.busy_timeout(Duration::from_secs(5))?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let value = stage(&tx, crate::now_ms())?;
    tx.commit()?;
    Ok(value)
}
pub(crate) fn run() -> i32 {
    let mut args = std::env::args_os().skip(2);
    let (Some(path), None) = (args.next(), args.next()) else {
        eprintln!("publish-regular-risk-owners EXISTING_PLAYERS_SQLITE");
        return 2;
    };
    match publish(Path::new(&path)) {
        Ok(v) => {
            println!("{v}");
            0
        }
        Err(e) => {
            eprintln!("Regular risk owners not published: {e}");
            1
        }
    }
}
