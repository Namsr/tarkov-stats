use super::{JOURNAL, RISK, SCHEMA, schema_contract};
use rusqlite::{Connection, Error, OptionalExtension, Result, Transaction, TransactionBehavior};
use serde::Serialize;
use sha2::{Digest, Sha256};

const BEFORE: &str = "cf6164fa7cf9be2a6777b2f357f5fde3f77a9f682fefe0d93c82c4667a299560";
const AFTER: &str = "4266971f0e08e0623f36b481a78d4c75046cb35808d32a4aac63861213c5b52e";
const COHORT_INDEX: &str = "ccb11ef4d77442e45bede2de23189d66fecbdcf0a5155faeafff64ec2c124e2e";
const OPTIONAL_INDEX: &str = "idx_player_profiles_seasonal_metrics";

fn fingerprint(value: &impl Serialize) -> Result<String> {
    let encoded = serde_json::to_vec(value).map_err(|_| Error::InvalidQuery)?;
    Ok(format!("{:x}", Sha256::digest(encoded)))
}

fn remove_known_fields(body: &str, table: &str, fields: &[&str]) -> Result<String> {
    let marker = format!("CREATE TABLE IF NOT EXISTS {table} (\n");
    let (head, rest) = body.split_once(&marker).ok_or(Error::InvalidQuery)?;
    let (definition, tail) = rest.split_once("\n);").ok_or(Error::InvalidQuery)?;
    let mut definition = definition.to_owned();
    for field in fields {
        let line = format!("  {field} INTEGER,\n");
        if definition.matches(&line).count() != 1 {
            return Err(Error::InvalidQuery);
        }
        definition = definition.replacen(&line, "", 1);
    }
    Ok(format!("{head}{marker}{definition}\n);{tail}"))
}

fn synthetic_legacy() -> Result<Connection> {
    let mut legacy = SCHEMA.to_owned();
    let widened = ", 'direct_profile'";
    if legacy.matches(widened).count() != 1 {
        return Err(Error::InvalidQuery);
    }
    legacy = legacy.replacen(widened, "", 1);
    legacy = remove_known_fields(
        &legacy,
        "player_profiles",
        &[
            "total_raids",
            "survived",
            "deaths",
            "total_kills",
            "longest_win_streak",
            "level",
            "linked_pvp_achievement_count",
        ],
    )?;
    legacy = remove_known_fields(&legacy, "progression_intervals", &["score_sample_n"])?;
    let db = Connection::open_in_memory()?;
    db.execute_batch(include_str!("seasonal_legacy_snapshot_predecessor.sql"))?;
    db.execute_batch(&legacy)?;
    db.execute_batch(JOURNAL)?;
    db.execute_batch(RISK)?;
    db.execute_batch(include_str!("seasonal_legacy_journal_predecessor.sql"))?;
    db.execute_batch(include_str!("seasonal_legacy_snapshot_fixture.sql"))?;
    Ok(db)
}

pub(super) fn schema_excluding_known_optional_index(
    db: &Connection,
) -> Result<Option<super::SchemaContract>> {
    let mut observed = schema_contract(db)?;
    if let Some(index) = observed.remove(OPTIONAL_INDEX)
        && fingerprint(&index)? != COHORT_INDEX
    {
        return Ok(None);
    }
    Ok(Some(observed))
}

fn current_variant_without_writes(db: &Connection) -> Result<bool> {
    let Some(observed) = schema_excluding_known_optional_index(db)? else {
        return Ok(false);
    };
    let revision = db
        .query_row(
            "SELECT revision FROM risk_population_revisions WHERE scope='seasonal'",
            [],
            |r| r.get::<_, i64>(0),
        )
        .optional()?;
    Ok(matches!(revision, Some(value) if value >= 1) && fingerprint(&observed)? == AFTER)
}

fn counts(db: &Connection) -> Result<(i64, i64, i64, i64)> {
    db.query_row(
        "SELECT (SELECT COUNT(*) FROM season_cycles), (SELECT COUNT(*) FROM player_profiles),
                (SELECT COUNT(*) FROM progression_snapshots), (SELECT COUNT(*) FROM progression_intervals)",
        [],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
    )
}

fn risk_revision(db: &Connection) -> Result<i64> {
    db.query_row(
        "SELECT revision FROM risk_population_revisions WHERE scope='seasonal'",
        [],
        |r| r.get(0),
    )
}

fn stage_verified_legacy(tx: &Transaction<'_>) -> Result<()> {
    if fingerprint(&schema_contract(tx)?)? != BEFORE {
        return Err(Error::InvalidQuery);
    }
    let count = counts(tx)?;
    if count.0 > 10_000 || count.1 > 100_000 || count.2 > 300_000 || count.3 > 300_000 {
        return Err(Error::InvalidQuery);
    }
    let revision = risk_revision(tx)?;
    if !(1..i64::MAX).contains(&revision) {
        return Err(Error::InvalidQuery);
    }
    let seq: Option<i64> = tx
        .query_row(
            "SELECT seq FROM sqlite_sequence WHERE name='progression_snapshots'",
            [],
            |r| r.get(0),
        )
        .optional()?;
    tx.execute_batch(include_str!(
        "seasonal_legacy_snapshot_migration_rebuild.sql"
    ))?;
    if let Some(seq) = seq {
        tx.execute(
            "UPDATE sqlite_sequence SET seq=MAX(seq,?1) WHERE name='progression_snapshots'",
            [seq],
        )?;
        tx.execute(
            "INSERT INTO sqlite_sequence(name,seq) SELECT 'progression_snapshots',?1
             WHERE NOT EXISTS (SELECT 1 FROM sqlite_sequence WHERE name='progression_snapshots')",
            [seq],
        )?;
    }
    tx.execute_batch(include_str!(
        "seasonal_legacy_snapshot_migration_columns.sql"
    ))?;
    // Both rewrites dropped revision triggers from exactly the recognized old layout.
    // Reinstall them as one repair, leaving the existing counter/data intact.
    tx.execute_batch(RISK)?;
    tx.execute_batch("DROP TRIGGER leaderboard_seasonal_profile_update;")?;
    tx.execute_batch(JOURNAL)?;
    if counts(tx)? != count
        || risk_revision(tx)? != revision + 1
        || !current_variant_without_writes(tx)?
    {
        return Err(Error::InvalidQuery);
    }
    Ok(())
}

fn migrate_synthetic(db: &mut Connection) -> Result<()> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    stage_verified_legacy(&tx)?;
    tx.commit()
}

#[cfg(target_os = "linux")]
pub(super) fn seeded_before_for_persisted_fixture() -> Result<Connection> {
    synthetic_legacy()
}

#[cfg(target_os = "linux")]
pub(super) fn migrate_persisted_fixture_and_check_rows(db: &mut Connection) -> Result<()> {
    fn read_retained(db: &Connection) -> Result<Vec<Vec<String>>> {
        // Project only business rows that must survive exactly; nullable-portrait
        // and derived backfill fields must instead follow the legacy migration.
        let statements = [
            "SELECT json_array(id,mode,cycle_id,aid,profile_updated_at,upstream_updated_at,captured_at,local_date,pmc_raids,stats_json) FROM progression_snapshots ORDER BY id",
            "SELECT json_array(id,mode,cycle_id,aid,from_snapshot_id,to_snapshot_id) FROM progression_intervals ORDER BY id",
            "SELECT json_array(mode,cycle_id,aid,nickname,experience,pmc_raids,linked_pvp_achievements) FROM player_profiles ORDER BY mode,cycle_id,aid",
            "SELECT json_array(mode,cycle_id,starts_at,ends_at,enabled,upstream_contract) FROM season_cycles ORDER BY cycle_id",
        ];
        let mut out = Vec::new();
        for sql in statements {
            let mut stmt = db.prepare(sql)?;
            let rows = stmt.query_map([], |row| row.get(0))?;
            out.push(rows.collect::<Result<Vec<_>>>()?);
        }
        Ok(out)
    }

    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if fingerprint(&schema_contract(&tx)?)? != BEFORE {
        return Err(Error::InvalidQuery);
    }
    let before = read_retained(&tx)?;
    stage_verified_legacy(&tx)?;
    let structure_ok: String = tx.query_row("PRAGMA quick_check", [], |r| r.get(0))?;
    let highwater: i64 = tx.query_row(
        "SELECT seq FROM sqlite_sequence WHERE name='progression_snapshots'",
        [],
        |r| r.get(0),
    )?;
    if before != read_retained(&tx)?
        || !current_variant_without_writes(&tx)?
        || structure_ok != "ok"
        || highwater != 300
        || risk_revision(&tx)? != 90
    {
        return Err(Error::InvalidQuery);
    }
    tx.commit()
}

fn repair_seed_under_exact_schema(
    tx: &Transaction<'_>,
    cold: &super::SchemaContract,
) -> Result<bool> {
    let observed = schema_excluding_known_optional_index(tx)?.ok_or(Error::InvalidQuery)?;
    if &observed != cold && fingerprint(&observed)? != AFTER {
        return Err(Error::InvalidQuery);
    }
    let revision = tx
        .query_row(
            "SELECT revision FROM risk_population_revisions WHERE scope='seasonal'",
            [],
            |r| r.get::<_, i64>(0),
        )
        .optional()?;
    match revision {
        Some(value) if value >= 1 => return Ok(false),
        Some(_) => return Err(Error::InvalidQuery),
        None => {}
    }
    // Exact tables and all trigger bodies are already present. Repair only the
    // missing Seasonal seed as the legacy initializer does, not another scope.
    if tx.execute(
        "INSERT OR IGNORE INTO risk_population_revisions VALUES ('seasonal', 0)",
        [],
    )? != 1
        || tx.execute(
            "UPDATE risk_population_revisions SET revision=revision+1 WHERE scope='seasonal'",
            [],
        )? != 1
        || risk_revision(tx)? != 1
    {
        return Err(Error::InvalidQuery);
    }
    Ok(true)
}

fn canonical_cold_schema() -> Result<super::SchemaContract> {
    let mut reference = Connection::open_in_memory()?;
    super::initialize_empty(&mut reference)?;
    schema_contract(&reference)
}

fn repair_seed_in_synthetic(db: &mut Connection) -> Result<bool> {
    let cold = canonical_cold_schema()?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let repaired = repair_seed_under_exact_schema(&tx, &cold)?;
    tx.commit()?;
    Ok(repaired)
}

pub(super) fn check_missing_risk_seed() -> Result<()> {
    let mut db = synthetic_legacy()?;
    migrate_synthetic(&mut db)?;
    db.execute(
        "DELETE FROM risk_population_revisions WHERE scope='seasonal'",
        [],
    )?;
    if !repair_seed_in_synthetic(&mut db)? || repair_seed_in_synthetic(&mut db)? {
        return Err(Error::InvalidQuery);
    }
    Ok(())
}

pub(super) fn check() -> Result<()> {
    let mut synthetic = synthetic_legacy()?;
    migrate_synthetic(&mut synthetic)?;
    let _: i64 = synthetic.query_row(
        "SELECT seq FROM sqlite_sequence WHERE name='progression_snapshots' AND seq>=300",
        [],
        |r| r.get(0),
    )?;
    if !current_variant_without_writes(&synthetic)? || risk_revision(&synthetic)? != 90 {
        return Err(Error::InvalidQuery);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_legacy_compatibility_migrates_as_one_transaction_and_keeps_history() -> Result<()> {
        let mut db = synthetic_legacy()?;
        migrate_synthetic(&mut db)?;
        assert_eq!(risk_revision(&db)?, 90);
        let p = db.query_row(
            "SELECT total_raids,survived,linked_pvp_achievement_count FROM player_profiles
             WHERE mode='seasonal' AND aid=42",
            [],
            |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, i64>(2)?,
                ))
            },
        )?;
        assert_eq!(p, (19, 6, 2));
        let invalid: Option<i64> = db.query_row(
            "SELECT linked_pvp_achievement_count FROM player_profiles WHERE mode='seasonal' AND aid=43",
            [], |r| r.get(0),
        )?;
        assert_eq!(invalid, None);
        let refs: (i64, i64, Option<i64>) = db.query_row(
            "SELECT from_snapshot_id,to_snapshot_id,score_sample_n FROM progression_intervals",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )?;
        assert_eq!(refs, (3, 9, None));
        let journal = || {
            db.query_row(
                "SELECT revision FROM leaderboard_seasonal_profile_changes WHERE aid=42",
                [],
                |r| r.get::<_, i64>(0),
            )
        };
        let prior = journal()?;
        db.execute(
            "UPDATE player_profiles SET confirmed_banned=1 WHERE mode='seasonal' AND aid=42",
            [],
        )?;
        assert_eq!(journal()?, prior + 1);
        db.execute(
            "INSERT INTO progression_snapshots(mode,cycle_id,aid,profile_updated_at,upstream_updated_at,captured_at,local_date)
             VALUES ('seasonal','fixture',42,3,3,3,'2026-12-18')",
            [],
        )?;
        assert_eq!(db.last_insert_rowid(), 301);
        assert!(migrate_synthetic(&mut db).is_err());
        assert!(current_variant_without_writes(&db)?);
        Ok(())
    }

    #[test]
    fn checks_exact_optional_index_and_never_accepts_spoofed_body() -> Result<()> {
        let mut db = synthetic_legacy()?;
        migrate_synthetic(&mut db)?;
        db.execute_batch(include_str!("seasonal_legacy_cohort_index.sql"))?;
        let before: i64 = db.query_row("SELECT total_changes()", [], |r| r.get(0))?;
        assert!(current_variant_without_writes(&db)?);
        assert_eq!(
            db.query_row("SELECT total_changes()", [], |r| r.get::<_, i64>(0))?,
            before
        );
        db.execute_batch(
            "DROP INDEX idx_player_profiles_seasonal_metrics;
             CREATE INDEX idx_player_profiles_seasonal_metrics ON player_profiles(aid);",
        )?;
        assert!(!current_variant_without_writes(&db)?);
        Ok(())
    }

    #[test]
    fn deliberately_uncommitted_full_transition_leaves_history_and_schema_unchanged() -> Result<()>
    {
        let mut db = synthetic_legacy()?;
        let before = schema_contract(&db)?;
        {
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            stage_verified_legacy(&tx)?;
            assert!(current_variant_without_writes(&tx)?);
        }
        assert_eq!(schema_contract(&db)?, before);
        assert_eq!(risk_revision(&db)?, 89);
        assert_eq!(
            db.query_row(
                "SELECT seq FROM sqlite_sequence WHERE name='progression_snapshots'",
                [],
                |r| r.get::<_, i64>(0)
            )?,
            300
        );
        Ok(())
    }
    #[test]
    fn warm_shape_without_risk_row_is_not_current_and_does_not_repair_on_read() -> Result<()> {
        let mut db = synthetic_legacy()?;
        migrate_synthetic(&mut db)?;
        db.execute(
            "DELETE FROM risk_population_revisions WHERE scope='seasonal'",
            [],
        )?;
        let before: i64 = db.query_row("SELECT total_changes()", [], |r| r.get(0))?;
        assert!(!current_variant_without_writes(&db)?);
        assert_eq!(
            db.query_row("SELECT total_changes()", [], |r| r.get::<_, i64>(0))?,
            before
        );
        assert_eq!(
            db.query_row(
                "SELECT COUNT(*) FROM risk_population_revisions WHERE scope='seasonal'",
                [],
                |r| r.get::<_, i64>(0)
            )?,
            0
        );
        Ok(())
    }

    #[test]
    fn accepts_exact_optional_index_on_canonical_cold_warm_schema_but_not_spoof() -> Result<()> {
        let mut db = Connection::open_in_memory()?;
        super::super::initialize_empty(&mut db)?;
        let mut expected = Connection::open_in_memory()?;
        super::super::initialize_empty(&mut expected)?;
        db.execute_batch(include_str!("seasonal_legacy_cohort_index.sql"))?;
        super::super::verify_without_writes(&db, &expected)?;
        db.execute_batch(
            "DROP INDEX idx_player_profiles_seasonal_metrics;
            CREATE INDEX idx_player_profiles_seasonal_metrics ON player_profiles(aid);",
        )?;
        assert!(super::super::verify_without_writes(&db, &expected).is_err());
        Ok(())
    }
    #[test]
    fn risk_seed_repair_preserves_other_scope_and_optional_index_on_both_shapes() -> Result<()> {
        let mut cold = Connection::open_in_memory()?;
        super::super::initialize_empty(&mut cold)?;
        let mut modern = synthetic_legacy()?;
        migrate_synthetic(&mut modern)?;
        for db in [&mut cold, &mut modern] {
            db.execute_batch(include_str!("seasonal_legacy_cohort_index.sql"))?;
            db.execute_batch(
                "INSERT INTO risk_population_revisions VALUES ('regular', 71);
                 DELETE FROM risk_population_revisions WHERE scope='seasonal';",
            )?;
            let shape = schema_contract(db)?;
            let counts_before = counts(db)?;
            assert!(repair_seed_in_synthetic(db)?);
            assert_eq!(risk_revision(db)?, 1);
            assert_eq!(schema_contract(db)?, shape);
            assert_eq!(counts(db)?, counts_before);
            let regular: i64 = db.query_row(
                "SELECT revision FROM risk_population_revisions WHERE scope='regular'",
                [],
                |r| r.get(0),
            )?;
            assert_eq!(regular, 71);
            let changes: i64 = db.query_row("SELECT total_changes()", [], |r| r.get(0))?;
            assert!(!repair_seed_in_synthetic(db)?);
            assert_eq!(
                db.query_row("SELECT total_changes()", [], |r| r.get::<_, i64>(0))?,
                changes
            );
        }
        Ok(())
    }

    #[test]
    fn risk_seed_repair_is_atomic_and_refuses_unknown_trigger_body() -> Result<()> {
        let mut db = Connection::open_in_memory()?;
        super::super::initialize_empty(&mut db)?;
        let cold = canonical_cold_schema()?;
        db.execute(
            "DELETE FROM risk_population_revisions WHERE scope='seasonal'",
            [],
        )?;
        {
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            assert!(repair_seed_under_exact_schema(&tx, &cold)?);
            assert_eq!(risk_revision(&tx)?, 1);
        }
        assert!(risk_revision(&db).is_err());
        db.execute_batch(
            "DROP TRIGGER risk_seasonal_season_cycles_insert;
             CREATE TRIGGER risk_seasonal_season_cycles_insert AFTER INSERT ON season_cycles
             BEGIN SELECT 42; END;",
        )?;
        assert!(repair_seed_in_synthetic(&mut db).is_err());
        assert!(risk_revision(&db).is_err());
        Ok(())
    }
    #[test]
    fn risk_seed_repair_refuses_existing_corrupt_revision_without_writes() -> Result<()> {
        for value in ["0", "-1", "'invalid'", "1.5"] {
            let mut db = Connection::open_in_memory()?;
            super::super::initialize_empty(&mut db)?;
            db.execute_batch(&format!(
                "UPDATE risk_population_revisions SET revision={value} WHERE scope='seasonal';"
            ))?;
            let writes = db.total_changes();
            assert!(repair_seed_in_synthetic(&mut db).is_err());
            assert_eq!(db.total_changes(), writes);
        }
        Ok(())
    }
}
