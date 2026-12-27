//! Compatibility proof only: no database path or production startup integration.
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use std::error::Error;

type Result<T> = std::result::Result<T, Box<dyn Error>>;
type Schema = Vec<(String, String, String)>;
const CANON: &str = include_str!("progression_interval_schema.sql");
const PUBLISH_CAS: &str = include_str!("progression_materialization_cas_fixture.sql");
const SAMPLE_COLUMN: &str = "  score_sample_n INTEGER,\n";
const ADD_SAMPLE: &str = "ALTER TABLE main.progression_intervals ADD COLUMN score_sample_n INTEGER";

fn schema(db: &Connection) -> Result<Schema> {
    let mut query = db.prepare(
        "SELECT type, name, sql FROM main.sqlite_schema
         WHERE sql IS NOT NULL AND tbl_name IN ('progression_intervals','progression_materializations')
         ORDER BY type,name",
    )?;
    let rows = query
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
        .collect::<rusqlite::Result<_>>()?;
    Ok(rows)
}

fn legacy_ddl() -> Result<String> {
    if CANON.matches(SAMPLE_COLUMN).count() != 1 {
        return Err("canonical sample column changed".into());
    }
    Ok(CANON.replacen(SAMPLE_COLUMN, "", 1))
}

fn prepare(db: &mut Connection) -> Result<&'static str> {
    // Generate exact fingerprints in separate in-memory SQLite. In particular,
    // modern CREATE and legacy ADD COLUMN have different physical column order.
    let expected = Connection::open_in_memory()?;
    expected.execute_batch(CANON)?;
    let fresh = schema(&expected)?;
    let old = Connection::open_in_memory()?;
    old.execute_batch(&legacy_ddl()?)?;
    let legacy = schema(&old)?;
    old.execute_batch(ADD_SAMPLE)?;
    let upgraded = schema(&old)?;

    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let here = schema(&tx)?;
    let action = if here.is_empty() {
        tx.execute_batch(CANON)?;
        "created"
    } else if here == legacy {
        tx.execute_batch(ADD_SAMPLE)?;
        "migrated-score-sample"
    } else if here == fresh || here == upgraded {
        "already-current"
    } else {
        return Err("interval/materialization schema differs from reviewed shapes".into());
    };
    let after = schema(&tx)?;
    if after != fresh && after != upgraded {
        return Err("interval/materialization schema did not reach a reviewed shape".into());
    }
    tx.commit()?;
    Ok(action)
}

fn generation_cas(db: &Connection, mode: &str, cycle: &str, observed: i64) -> Result<Option<i64>> {
    Ok(db
        .query_row(
            PUBLISH_CAS,
            params![mode, cycle, observed + 1, 987, 2, observed],
            |r| r.get(0),
        )
        .optional()?)
}

fn self_check() -> Result<()> {
    let mut db = Connection::open_in_memory()?;
    if prepare(&mut db)? != "created" || prepare(&mut db)? != "already-current" {
        return Err("unexpected cold/repeat schema result".into());
    }
    if generation_cas(&db, "regular", "persistent", 0)? != Some(1)
        || generation_cas(&db, "regular", "persistent", 0)?.is_some()
    {
        return Err("generation compare-and-swap failed".into());
    }
    Ok(())
}

pub(crate) fn run() -> i32 {
    let mut args = std::env::args_os().skip(2);
    if args.next().as_deref() != Some(std::ffi::OsStr::new("--synthetic-self-check"))
        || args.next().is_some()
    {
        eprintln!("expected only --synthetic-self-check; no database path is supported");
        return 64;
    }
    match self_check() {
        Ok(()) => {
            println!(
                r#"{{"ok":true,"scope":"synthetic-progression-intervals-and-materializations"}}"#
            );
            0
        }
        Err(error) => {
            eprintln!("progression interval schema: {error}");
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const INTERVAL: &str =
        "INSERT INTO progression_intervals
           (id,mode,cycle_id,aid,from_snapshot_id,to_snapshot_id,ended_at,local_date,
            elapsed_days,status,experience,pmc_raids,scav_raids,pmc_survived,pmc_deaths,pmc_kills,killed_pmc)
          VALUES (?1,'regular','persistent',3,11,17,100,'2026-01-01',1.25,?2,15,2,1,1,1,2,3)";

    #[test]
    fn canonical_fresh_shape_and_check_constraint() -> Result<()> {
        self_check()?;
        let mut db = Connection::open_in_memory()?;
        assert_eq!(prepare(&mut db)?, "created");
        assert!(db.execute(INTERVAL, params![21, "unknown"]).is_err());
        db.execute(INTERVAL, params![21, "schema_anomaly"])?;
        assert_eq!(
            db.query_row(
                "SELECT score_sample_n,confidence,score_version FROM progression_intervals",
                [],
                |r| Ok((
                    r.get::<_, Option<i64>>(0)?,
                    r.get::<_, f64>(1)?,
                    r.get::<_, i64>(2)?
                ))
            )?,
            (None, 0.0, 1)
        );
        Ok(())
    }

    #[test]
    fn legacy_add_preserves_ids_sequence_indexes_and_generation_cas() -> Result<()> {
        let mut db = Connection::open_in_memory()?;
        db.execute_batch(&legacy_ddl()?)?;
        db.execute(INTERVAL, params![21, "valid"])?;
        db.execute(INTERVAL, params![900, "reset"])
            .expect_err("composite interval key must be unique");
        db.execute(
            "UPDATE sqlite_sequence SET seq=900 WHERE name='progression_intervals'",
            [],
        )?;
        db.execute_batch("INSERT INTO progression_materializations VALUES('regular','persistent',7,123,1),('seasonal','s1',20,456,1);")?;
        assert_eq!(prepare(&mut db)?, "migrated-score-sample");
        assert_eq!(prepare(&mut db)?, "already-current");
        assert_eq!(db.query_row("SELECT id,from_snapshot_id,to_snapshot_id,score_sample_n FROM progression_intervals",[], |r| Ok((r.get::<_, i64>(0)?,r.get::<_, i64>(1)?,r.get::<_, i64>(2)?,r.get::<_, Option<i64>>(3)?)))?,(21,11,17,None));
        assert_eq!(
            db.query_row(
                "SELECT seq FROM sqlite_sequence WHERE name='progression_intervals'",
                [],
                |r| r.get::<_, i64>(0)
            )?,
            900
        );
        assert_eq!(db.query_row("SELECT count(*) FROM pragma_index_xinfo('idx_progression_intervals_cycle_valid_end') WHERE \"desc\"=1",[],|r| r.get::<_,i64>(0))?,2);
        assert_eq!(generation_cas(&db, "regular", "persistent", 6)?, None);
        assert_eq!(generation_cas(&db, "regular", "persistent", 7)?, Some(8));
        assert_eq!(db.query_row("SELECT generation,materialized_at,score_version FROM progression_materializations WHERE mode='seasonal' AND cycle_id='s1'",[],|r| Ok((r.get::<_,i64>(0)?,r.get::<_,i64>(1)?,r.get::<_,i64>(2)?)))?,(20,456,1));
        Ok(())
    }

    #[test]
    fn mixed_schema_is_left_unchanged() -> Result<()> {
        let mut db = Connection::open_in_memory()?;
        db.execute_batch(&legacy_ddl()?)?;
        db.execute_batch("DROP TABLE progression_materializations; CREATE TABLE progression_materializations(generation TEXT);")?;
        let before = schema(&db)?;
        assert!(prepare(&mut db).is_err());
        assert_eq!(schema(&db)?, before);
        Ok(())
    }
}
