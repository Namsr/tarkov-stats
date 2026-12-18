//! Progression snapshot/revision slice. Only exposed as a synthetic self-check.
use rusqlite::{Connection, OptionalExtension, TransactionBehavior};
use std::error::Error;

type Result<T> = std::result::Result<T, Box<dyn Error>>;
const DDL: &str = include_str!("progression_snapshot_schema.sql");
const REVISION: &str = include_str!("progression_snapshot_revision.sql");
const COPY: &str = include_str!("progression_snapshot_legacy_copy.sql");
const UPDATE_SEQUENCE: &str =
    "UPDATE main.sqlite_sequence SET seq = max(seq, ?1) WHERE name = 'progression_snapshots'";
const INSERT_SEQUENCE: &str = "INSERT INTO main.sqlite_sequence(name, seq) SELECT 'progression_snapshots', ?1 WHERE NOT EXISTS (SELECT 1 FROM main.sqlite_sequence WHERE name='progression_snapshots')";
const LEGACY: &[&str] = &[
    "id",
    "aid",
    "upstream_updated_at",
    "captured_at",
    "series_id",
    "nickname",
    "side",
    "prestige",
    "level",
    "experience",
    "hours",
    "total_raids",
    "pmc_raids",
    "scav_raids",
    "survived",
    "deaths",
    "pmc_deaths",
    "total_kills",
    "killed_pmc",
    "run_through",
    "longest_win_streak",
    "achv_count",
    "achievements",
    "stats_json",
];
fn objects(db: &Connection) -> Result<Vec<(String, String, String)>> {
    let mut stmt = db.prepare(
        "SELECT type,name,sql FROM main.sqlite_schema
    WHERE tbl_name='progression_snapshots' AND sql IS NOT NULL ORDER BY type,name",
    )?;
    let out = stmt
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
        .collect::<rusqlite::Result<_>>()?;
    Ok(out)
}
fn names(db: &Connection) -> Result<Vec<String>> {
    let mut stmt = db.prepare(
        "SELECT name FROM pragma_table_xinfo('progression_snapshots','main') ORDER BY name",
    )?;
    let out = stmt
        .query_map([], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    Ok(out)
}
fn has(db: &Connection, n: &str) -> Result<bool> {
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM main.sqlite_schema WHERE name=?1 COLLATE NOCASE)",
        [n],
        |r| r.get(0),
    )?)
}
fn expected(db: &Connection) -> Result<bool> {
    let probe = Connection::open_in_memory()?;
    probe.execute_batch(DDL)?;
    let have = objects(db)?;
    Ok(objects(&probe)?.iter().all(|x| have.contains(x)))
}
fn revision_objects(db: &Connection) -> Result<Vec<(String, String, String)>> {
    let mut stmt = db.prepare(
        "SELECT type,name,sql FROM main.sqlite_schema
   WHERE name IN ('progression_personal_revisions',
                  'progression_snapshot_revision_insert','progression_snapshot_revision_update')
   ORDER BY type,name",
    )?;
    let out = stmt
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
        .collect::<rusqlite::Result<_>>()?;
    Ok(out)
}
fn ensure_revision_schema(db: &Connection) -> Result<()> {
    let probe = Connection::open_in_memory()?;
    probe.execute_batch(DDL)?;
    probe.execute_batch(REVISION)?;
    let expected = revision_objects(&probe)?;
    if !revision_objects(db)?
        .iter()
        .all(|obj| expected.contains(obj))
    {
        return Err("unexpected snapshot revision ledger or trigger; left unchanged".into());
    }
    db.execute_batch(REVISION)?;
    if revision_objects(db)? != expected {
        return Err("snapshot revision schema differs".into());
    }
    Ok(())
}
fn prepare(db: &mut Connection) -> Result<&'static str> {
    db.pragma_update(None, "foreign_keys", true)?;
    db.pragma_update(None, "legacy_alter_table", false)?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if has(&tx, "progression_snapshots_legacy")? {
        return Err("unexpected legacy staging table".into());
    }
    let action = if !has(&tx, "progression_snapshots")? {
        tx.execute_batch(DDL)?;
        ensure_revision_schema(&tx)?;
        "created"
    } else if expected(&tx)? {
        ensure_revision_schema(&tx)?;
        "already-current"
    } else {
        let mut legacy = LEGACY.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        legacy.sort();
        if names(&tx)? != legacy {
            return Err("not the supported legacy snapshot column set".into());
        }
        let root = objects(&tx)?;
        if root.len() != 1
            || root[0].0 != "table"
            || root[0].1 != "progression_snapshots"
            || !root[0].2.to_ascii_uppercase().contains("AUTOINCREMENT")
        {
            return Err("legacy snapshot table or attached objects are not supported".into());
        }
        let sql = root[0].2.to_ascii_lowercase();
        if sql.contains("check")
            || sql.contains("collate")
            || sql.contains("generated")
            || sql.contains("strict")
            || sql.contains("without")
        {
            return Err("unrecognized legacy constraints; left unchanged".into());
        }
        let mut indexes=tx.prepare("SELECT name, \"unique\", origin, partial FROM pragma_index_list('progression_snapshots','main')")?;
        let idx = indexes
            .query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, i64>(3)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        if idx.len() > 1 {
            return Err("multiple legacy indexes; left unchanged".into());
        }
        if let Some((name, unique, origin, partial)) = idx.first() {
            let mut cols =
                tx.prepare("SELECT name FROM pragma_index_info(?1,'main') ORDER BY seqno")?;
            let columns = cols
                .query_map([name], |r| r.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            if *unique != 1
                || origin != "u"
                || *partial != 0
                || columns
                    .iter()
                    .map(String::as_str)
                    .ne(["aid", "upstream_updated_at"])
            {
                return Err("unknown legacy uniqueness contract; left unchanged".into());
            }
        }
        drop(indexes);
        let primary: i64=tx.query_row(
   "SELECT count(*) FROM pragma_table_xinfo('progression_snapshots','main') WHERE name='id' AND upper(type)='INTEGER' AND pk=1 AND hidden=0",[],|r|r.get(0))?;
        let self_fk: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_foreign_key_list('progression_snapshots','main'))",
            [],
            |r| r.get(0),
        )?;
        let dependents: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM main.sqlite_schema
      WHERE sql IS NOT NULL AND NOT(type='table' AND name='progression_snapshots')
        AND instr(lower(sql),'progression_snapshots')>0)",
            [],
            |r| r.get(0),
        )?;
        if primary != 1 || self_fk || dependents {
            return Err("unknown dependent or primary-key contract; left unchanged".into());
        }
        let old_count: i64 =
            tx.query_row("SELECT count(*) FROM main.progression_snapshots", [], |r| {
                r.get(0)
            })?;
        let mut seq =
            tx.prepare("SELECT seq FROM main.sqlite_sequence WHERE name='progression_snapshots'")?;
        let old_sequence = seq
            .query_row([], |r| r.get::<_, i64>(0))
            .optional()?
            .unwrap_or(0);
        drop(seq);
        let distinct: i64 = tx.query_row(
            "SELECT count(*) FROM main.sqlite_sequence WHERE name='progression_snapshots'",
            [],
            |r| r.get(0),
        )?;
        if old_sequence < 0 || distinct > 1 {
            return Err("malformed legacy SQLite sequence".into());
        }
        tx.execute_batch(
            "ALTER TABLE main.progression_snapshots RENAME TO progression_snapshots_legacy",
        )?;
        tx.execute_batch(DDL)?;
        // As in the legacy no-mode TypeScript branch, copied rows fire the canonical insert trigger.
        ensure_revision_schema(&tx)?;
        tx.execute_batch(COPY)?;
        let copied: i64 =
            tx.query_row("SELECT count(*) FROM main.progression_snapshots", [], |r| {
                r.get(0)
            })?;
        if copied != old_count {
            return Err("legacy row count changed".into());
        }
        tx.execute_batch("DROP TABLE main.progression_snapshots_legacy")?;
        tx.execute(UPDATE_SEQUENCE, [old_sequence])?;
        tx.execute(INSERT_SEQUENCE, [old_sequence])?;
        "migrated"
    };
    if !expected(&tx)? {
        return Err("resulting snapshot schema differs from canonical".into());
    }
    tx.commit()?;
    Ok(action)
}
fn synthetic_self_check() -> Result<()> {
    let mut db = Connection::open_in_memory()?;
    if prepare(&mut db)? != "created" {
        return Err("unexpected fresh schema action".into());
    }
    db.execute("INSERT INTO progression_snapshots(aid,profile_updated_at,upstream_updated_at,captured_at,local_date) VALUES (42,10,10,11,'2026-01-01')", [])?;
    db.execute(
        "UPDATE progression_snapshots SET nickname='ignored fixture'",
        [],
    )?;
    db.execute("UPDATE progression_snapshots SET level=2", [])?;
    db.execute("DELETE FROM progression_snapshots WHERE aid=42", [])?;
    if prepare(&mut db)? != "already-current" {
        return Err("repeat initialization changed the result".into());
    }
    let rev:i64=db.query_row("SELECT revision FROM progression_personal_revisions WHERE mode='regular' AND cycle_id='persistent' AND aid=42",[],|r|r.get(0))?;
    if rev != 2 {
        return Err("unexpected canonical revision count".into());
    }
    Ok(())
}

pub(crate) fn run() -> i32 {
    let mut args = std::env::args_os().skip(2);
    if args.next().as_deref() != Some(std::ffi::OsStr::new("--synthetic-self-check"))
        || args.next().is_some()
    {
        eprintln!("only --synthetic-self-check is supported; no database path is accepted");
        return 64;
    }
    let result = synthetic_self_check().map(|()| {
        println!(
            r#"{{"ok":true,"scope":"synthetic-progression-snapshots-and-revisions","revision":2}}"#
        );
    });
    match result {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("progression snapshot schema: {e}");
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LEGACY: &str = r#"CREATE TABLE progression_snapshots(
 id INTEGER PRIMARY KEY AUTOINCREMENT, aid INTEGER NOT NULL, upstream_updated_at INTEGER NOT NULL,
 captured_at INTEGER NOT NULL, series_id INTEGER NOT NULL DEFAULT 1, nickname TEXT, side TEXT,
 prestige INTEGER, level INTEGER, experience INTEGER NOT NULL DEFAULT 0, hours REAL,total_raids INTEGER,
 pmc_raids INTEGER NOT NULL DEFAULT 0, scav_raids INTEGER NOT NULL DEFAULT 0,survived INTEGER,
 deaths INTEGER, pmc_deaths INTEGER NOT NULL DEFAULT 0, total_kills INTEGER, killed_pmc INTEGER NOT NULL DEFAULT 0,
 run_through INTEGER, longest_win_streak INTEGER, achv_count INTEGER, achievements TEXT, stats_json TEXT NOT NULL DEFAULT '{}',
 UNIQUE(aid,upstream_updated_at));"#;

    #[test]
    fn cold_snapshot_revision_self_check() -> Result<()> {
        synthetic_self_check()
    }

    #[test]
    fn historical_copy_increments_existing_ledger_without_reusing_ids() -> Result<()> {
        let mut db = Connection::open_in_memory()?;
        db.execute_batch(LEGACY)?;
        db.execute_batch(REVISION.split("CREATE TRIGGER").next().unwrap_or_default())?;
        db.execute_batch(
            "INSERT INTO progression_personal_revisions VALUES ('regular','persistent',42,30);
             INSERT INTO progression_snapshots(id,aid,upstream_updated_at,captured_at,survived,total_kills)
               VALUES (47,42,1704060000000,1704060120000,2,3);
             INSERT INTO progression_snapshots(id,aid,upstream_updated_at,captured_at,survived,total_kills)
               VALUES (900,99,1,1,2,3);
             DELETE FROM progression_snapshots WHERE id=900;",
        )?;
        assert_eq!(prepare(&mut db)?, "migrated");
        let rev: i64 = db.query_row(
            "SELECT revision FROM progression_personal_revisions WHERE mode='regular' AND cycle_id='persistent' AND aid=42",
            [],
            |row| row.get(0),
        )?;
        assert_eq!(rev, 31);
        assert_eq!(prepare(&mut db)?, "already-current");
        db.execute(
            "INSERT INTO progression_snapshots(aid,profile_updated_at,upstream_updated_at,captured_at,local_date)
             VALUES (99,2,2,3,'2024-01-01')",
            [],
        )?;
        assert_eq!(db.last_insert_rowid(), 901);
        Ok(())
    }

    #[test]
    fn malformed_legacy_copy_rolls_back_ledger_and_source() -> Result<()> {
        let mut db = Connection::open_in_memory()?;
        db.execute_batch(LEGACY)?;
        db.execute_batch(
            "INSERT INTO progression_snapshots(id,aid,upstream_updated_at,captured_at,survived,total_kills,stats_json)
             VALUES (10,42,1,1,2,3,'{}'),(11,42,2,2,2,3,'bad-json');",
        )?;
        assert!(prepare(&mut db).is_err());
        assert!(!has(&db, "progression_personal_revisions")?);
        assert!(!has(&db, "progression_snapshots_legacy")?);
        assert_eq!(
            db.query_row("SELECT count(*) FROM progression_snapshots", [], |row| row
                .get::<_, i64>(
                0
            ))?,
            2
        );
        assert_eq!(
            db.query_row(
                "SELECT seq FROM sqlite_sequence WHERE name='progression_snapshots'",
                [],
                |row| row.get::<_, i64>(0)
            )?,
            11
        );
        Ok(())
    }
}
