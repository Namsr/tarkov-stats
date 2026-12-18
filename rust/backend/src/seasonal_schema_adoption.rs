use rusqlite::{Connection, Error, Result, TransactionBehavior};
use std::collections::BTreeMap;

const SCHEMA: &str = include_str!("seasonal_schema_cold.sql");
const JOURNAL: &str = include_str!("seasonal_schema_journal.sql");
const RISK: &str = include_str!("seasonal_schema_risk.sql");

fn initialize_empty(db: &mut Connection) -> Result<()> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let uninitialized: bool = tx.query_row(
        "SELECT NOT EXISTS (SELECT 1 FROM main.sqlite_schema)",
        [],
        |row| row.get(0),
    )?;
    let version: i64 = tx.pragma_query_value(None, "user_version", |row| row.get(0))?;
    if !uninitialized || version != 0 {
        return Err(Error::InvalidQuery);
    }
    tx.execute_batch(SCHEMA)?;
    tx.execute_batch(JOURNAL)?;
    tx.execute_batch(RISK)?;
    tx.commit()
}

type SchemaContract = BTreeMap<String, (String, String, String)>;

fn schema_contract(db: &Connection) -> Result<SchemaContract> {
    let mut query = db.prepare(
        "SELECT name, type, tbl_name, sql FROM main.sqlite_schema
         WHERE name NOT GLOB 'sqlite_*' ORDER BY name",
    )?;
    let rows = query.query_map([], |row| {
        Ok((row.get(0)?, (row.get(1)?, row.get(2)?, row.get(3)?)))
    })?;
    rows.collect()
}

fn verify_without_writes(db: &Connection, expected: &Connection) -> Result<()> {
    let observed = legacy::schema_excluding_known_optional_index(db)?.ok_or(Error::InvalidQuery)?;
    if observed != schema_contract(expected)? {
        return Err(Error::InvalidQuery);
    }
    let risk: Option<i64> = db.query_row(
        "SELECT revision FROM risk_population_revisions WHERE scope='seasonal'",
        [],
        |row| row.get(0),
    )?;
    if !matches!(risk, Some(revision) if revision >= 1) {
        return Err(Error::InvalidQuery);
    }
    Ok(())
}

fn cold_self_check() -> Result<()> {
    let mut cold = Connection::open_in_memory()?;
    cold.pragma_update(None, "foreign_keys", true)?;
    initialize_empty(&mut cold)?;
    let mut reference = Connection::open_in_memory()?;
    initialize_empty(&mut reference)?;
    verify_without_writes(&cold, &reference)?;
    let integrity: String = cold.query_row("PRAGMA quick_check", [], |row| row.get(0))?;
    if integrity != "ok" {
        return Err(Error::InvalidQuery);
    }
    Ok(())
}

mod legacy {
    include!("seasonal_schema_legacy.rs");
}

pub(crate) fn run() -> i32 {
    let args: Vec<_> = std::env::args_os().skip(2).collect();
    let (result, marker) = match args.as_slice() {
        [flag] if flag == "--synthetic-self-check" => {
            (cold_self_check(), "SEASONAL_FULL_COLD_SCHEMA_SYNTHETIC_OK")
        }
        [flag] if flag == "--synthetic-legacy-self-check" => {
            (legacy::check(), "SEASONAL_KNOWN_LEGACY_SCHEMA_SYNTHETIC_OK")
        }
        _ => {
            eprintln!("init-seasonal-schema requires a synthetic self-check mode");
            return 2;
        }
    };
    match result {
        Ok(()) => {
            println!("{marker}");
            0
        }
        Err(error) => {
            eprintln!("seasonal schema self-check failed: {error}");
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Connection, initialize_empty, schema_contract, verify_without_writes};

    fn revision(db: &Connection) -> rusqlite::Result<i64> {
        db.query_row(
            "SELECT revision FROM risk_population_revisions WHERE scope='seasonal'",
            [],
            |row| row.get(0),
        )
    }

    #[test]
    fn canonical_cold_bootstrap_enables_actual_risk_and_journal_triggers() -> rusqlite::Result<()> {
        let mut db = Connection::open_in_memory()?;
        db.pragma_update(None, "foreign_keys", true)?;
        initialize_empty(&mut db)?;
        let shape = schema_contract(&db)?;
        for (kind, count) in [("table", 24), ("index", 14), ("trigger", 19)] {
            assert_eq!(shape.values().filter(|row| row.0 == kind).count(), count);
        }
        db.execute_batch(include_str!("seasonal_schema_cold_integration_fixture.sql"))?;
        assert_eq!(revision(&db)?, 3);
        let journal: (i64, i64) = db.query_row(
            "SELECT aid, revision FROM leaderboard_seasonal_profile_changes",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        assert_eq!(journal, (2, 2));
        let profile_revision: i64 = db.query_row(
            "SELECT revision FROM progression_personal_revisions WHERE aid=2",
            [],
            |row| row.get(0),
        )?;
        assert_eq!(profile_revision, 1);

        {
            let tx = db.transaction()?;
            tx.execute(
                "UPDATE player_profiles SET confirmed_banned=1 WHERE aid=2",
                [],
            )?;
            assert_eq!(revision(&tx)?, 4);
            assert!(
                tx.execute(
                    "INSERT INTO season_cycles(mode,cycle_id,starts_at) VALUES('pve','wrong',1)",
                    [],
                )
                .is_err()
            );
        }
        assert_eq!(revision(&db)?, 3);
        let mut trusted_synthetic = Connection::open_in_memory()?;
        initialize_empty(&mut trusted_synthetic)?;
        let before: i64 = db.query_row("SELECT total_changes()", [], |r| r.get(0))?;
        verify_without_writes(&db, &trusted_synthetic)?;
        assert_eq!(
            db.query_row("SELECT total_changes()", [], |r| r.get::<_, i64>(0))?,
            before
        );
        Ok(())
    }

    #[test]
    fn cold_entry_refuses_existing_data_and_nonzero_version() -> rusqlite::Result<()> {
        let mut db = Connection::open_in_memory()?;
        db.execute_batch("CREATE TABLE sentinel(data TEXT); INSERT INTO sentinel VALUES('old');")?;
        let schema = schema_contract(&db)?;
        assert!(initialize_empty(&mut db).is_err());
        assert_eq!(schema_contract(&db)?, schema);
        assert_eq!(
            db.query_row("SELECT data FROM sentinel", [], |r| r.get::<_, String>(0))?,
            "old"
        );
        let mut versioned = Connection::open_in_memory()?;
        versioned.pragma_update(None, "user_version", 7)?;
        assert!(initialize_empty(&mut versioned).is_err());
        assert!(schema_contract(&versioned)?.is_empty());
        Ok(())
    }
}
