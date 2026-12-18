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

#[cfg(target_os = "linux")]
fn export_synthetic_fixture(
    migrated_legacy: bool,
) -> std::result::Result<Vec<u8>, Box<dyn std::error::Error>> {
    use std::fs::{self, DirBuilder, File, Metadata, OpenOptions};
    use std::io::Read;
    use std::os::{
        fd::AsRawFd,
        unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
    };
    use std::path::{Path, PathBuf};
    use std::time::{SystemTime, UNIX_EPOCH};

    fn same(a: &Metadata, b: &Metadata) -> bool {
        a.dev() == b.dev() && a.ino() == b.ino()
    }
    struct FixtureDir {
        path: PathBuf,
        held: File,
        armed: bool,
    }
    impl FixtureDir {
        fn current(&self) -> std::io::Result<bool> {
            let held = self.held.metadata()?;
            let named = fs::symlink_metadata(&self.path)?;
            Ok(same(&held, &named) && named.is_dir() && named.mode() & 0o777 == 0o700)
        }
        fn child(&self) -> PathBuf {
            PathBuf::from(format!("/proc/self/fd/{}/cold.db", self.held.as_raw_fd()))
        }
        fn only_fixture_leaf(&self) -> std::io::Result<bool> {
            let owned = self.child();
            let Some(parent) = owned.parent() else {
                return Ok(false);
            };
            let mut entries = fs::read_dir(parent)?;
            Ok(entries
                .next()
                .transpose()?
                .is_some_and(|e| e.file_name() == "cold.db")
                && entries.next().transpose()?.is_none())
        }
    }
    impl Drop for FixtureDir {
        fn drop(&mut self) {
            if self.armed
                && self.current().unwrap_or(false)
                && fs::symlink_metadata(self.child())
                    .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
            {
                let _ = fs::remove_dir(&self.path);
            }
        }
    }

    let root = Path::new("/tmp");
    let root_meta = fs::symlink_metadata(root)?;
    if !root_meta.is_dir() || root_meta.uid() != 0 || root_meta.mode() & 0o1000 == 0 {
        return Err("synthetic fixture needs the fixed sticky system temp directory".into());
    }
    let stamp = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
    let path = root.join(format!(
        "tarkovstats-cold-synthetic-{}-{stamp}",
        std::process::id()
    ));
    DirBuilder::new().mode(0o700).create(&path)?;
    let held = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(&path)?;
    let mut temp = FixtureDir {
        path,
        held,
        armed: true,
    };
    if !temp.current()? {
        return Err("synthetic fixture parent identity changed".into());
    }
    let file = temp.child();
    let pinned_output = OpenOptions::new()
        .create_new(true)
        .write(true)
        .read(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&file)?;
    let first = pinned_output.metadata()?;
    let parent = temp.held.metadata()?;
    if !temp.current()?
        || !same(&first, &fs::symlink_metadata(&file)?)
        || !first.is_file()
        || first.nlink() != 1
        || first.mode() & 0o777 != 0o600
        || first.uid() != parent.uid()
    {
        return Err("invalid synthetic fixture file identity".into());
    }

    // Both the descriptor and the sole path are confined inside a retained private directory.
    let result = (|| -> std::result::Result<Vec<u8>, Box<dyn std::error::Error>> {
        let source = if migrated_legacy {
            legacy::seeded_before_for_persisted_fixture()?
        } else {
            let mut cold = Connection::open_in_memory()?;
            initialize_empty(&mut cold)?;
            cold
        };
        source.execute(
            "VACUUM INTO ?1",
            [file.to_str().ok_or("invalid synthetic fixture path")?],
        )?;
        drop(source);
        if migrated_legacy {
            let named_file = temp.path.join("cold.db");
            let named_before = fs::symlink_metadata(&named_file)?;
            if !temp.current()?
                || !temp.only_fixture_leaf()?
                || !same(&first, &named_before)
                || named_before.nlink() != 1
            {
                return Err("staged legacy fixture identity changed".into());
            }
            let mut staged = Connection::open_with_flags(
                &named_file,
                rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE
                    | rusqlite::OpenFlags::SQLITE_OPEN_NOFOLLOW
                    | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
            )?;
            legacy::migrate_persisted_fixture_and_check_rows(&mut staged)?;
            staged.close().map_err(|(_, error)| error)?;
            if !temp.only_fixture_leaf()? {
                return Err("staged legacy fixture retained an unexpected sidecar".into());
            }
        }
        let named = fs::symlink_metadata(&file)?;
        let out = pinned_output.metadata()?;
        if !temp.current()? || !same(&out, &named) || !same(&first, &out) || out.nlink() != 1 {
            return Err("synthetic fixture output identity changed".into());
        }
        let mut bytes = Vec::new();
        (&pinned_output)
            .take(2 * 1024 * 1024 + 1)
            .read_to_end(&mut bytes)?;
        if bytes.len() > 2 * 1024 * 1024 || !bytes.starts_with(b"SQLite format 3\0") {
            return Err("unexpected synthetic SQLite bytes".into());
        }
        Ok(bytes)
    })();
    let named = fs::symlink_metadata(&file)?;
    if !temp.current()? || !same(&first, &named) || named.nlink() != 1 {
        return Err("synthetic fixture cleanup identity changed".into());
    }
    drop(pinned_output);
    fs::remove_file(&file)?;
    fs::remove_dir(&temp.path)?;
    temp.armed = false;
    result
}

#[cfg(target_os = "linux")]
fn emit_synthetic_fixture(
    migrated_legacy: bool,
) -> std::result::Result<(), Box<dyn std::error::Error>> {
    use std::io::Write;
    let bytes = export_synthetic_fixture(migrated_legacy)?;
    let mut out = std::io::stdout().lock();
    out.write_all(&bytes)?;
    out.flush()?;
    Ok(())
}

mod legacy {
    include!("seasonal_schema_legacy.rs");
}

pub(crate) fn run() -> i32 {
    let args: Vec<_> = std::env::args_os().skip(2).collect();
    #[cfg(target_os = "linux")]
    if matches!(args.as_slice(), [flag] if flag == "--synthetic-export-sqlite" || flag == "--synthetic-export-migrated-sqlite")
    {
        let migrated = args[0] == "--synthetic-export-migrated-sqlite";
        return match emit_synthetic_fixture(migrated) {
            Ok(()) => 0,
            Err(error) => {
                eprintln!("seasonal synthetic fixture export failed: {error}");
                1
            }
        };
    }
    let (result, marker) = match args.as_slice() {
        [flag] if flag == "--synthetic-self-check" => {
            (cold_self_check(), "SEASONAL_FULL_COLD_SCHEMA_SYNTHETIC_OK")
        }
        [flag] if flag == "--synthetic-legacy-self-check" => {
            (legacy::check(), "SEASONAL_KNOWN_LEGACY_SCHEMA_SYNTHETIC_OK")
        }
        [flag] if flag == "--synthetic-missing-risk-self-check" => (
            legacy::check_missing_risk_seed(),
            "SEASONAL_MISSING_RISK_SEED_SYNTHETIC_OK",
        ),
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
