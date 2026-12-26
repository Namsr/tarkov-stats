//! Explicit cold provisioning on a private, offline SQLite file.
//! Neither run-axis-worker nor the HTTP server calls this module.

pub(crate) fn run() -> i32 {
    let mut args = std::env::args_os().skip(2);
    let (Some(flag), Some(path), None) = (args.next(), args.next(), args.next()) else {
        return usage();
    };
    if flag != "--db" {
        return usage();
    }
    #[cfg(unix)]
    {
        match unix::initialize(std::path::Path::new(&path)) {
            Ok(state) => {
                println!(r#"{{"event":"axis_worker_db_init_v1","state":"{state}"}}"#);
                0
            }
            Err(reason) => {
                eprintln!("AXIS SQLite initialization held: {reason}");
                1
            }
        }
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        eprintln!("AXIS SQLite initialization requires a private Unix filesystem");
        1
    }
}

fn usage() -> i32 {
    eprintln!("usage: tarkov-backend init-axis-worker-db --db /absolute/existing-empty-file");
    2
}

#[cfg(unix)]
mod unix {
    use rusqlite::{Connection, OpenFlags, TransactionBehavior, types::Value};
    use std::{
        fs::{self, File, Metadata},
        io::ErrorKind,
        os::unix::fs::{FileExt, MetadataExt},
        path::Path,
        time::Duration,
    };

    const COLD_SQL: &str = include_str!("axis_worker_cold.sql");
    const SIDECARS: [&str; 3] = ["-wal", "-shm", "-journal"];
    const STATE_TABLES: [&str; 7] = [
        "axis_archive_seasons",
        "axis_archive_state",
        "axis_league_snapshot",
        "axis_participant_migration",
        "axis_player_state",
        "axis_prediction_state",
        "axis_preview_state",
    ];

    type Check<T> = Result<T, &'static str>;
    type Layout = Vec<(String, String, String, Option<String>)>;

    fn sql<T>(result: rusqlite::Result<T>) -> Check<T> {
        result.map_err(|_| "SQLite operation failed")
    }

    fn same(a: &Metadata, b: &Metadata) -> bool {
        a.dev() == b.dev() && a.ino() == b.ino()
    }

    // The operator must keep this directory exclusive and the site/worker off
    // this file. This is not a migration or a live multi-writer admission lock.
    fn private_file(path: &Path) -> Check<Metadata> {
        let invalid = "expected a private, canonical, existing SQLite file";
        if !path.is_absolute()
            || fs::canonicalize(path).map_err(|_| invalid)?.as_os_str() != path.as_os_str()
        {
            return Err(invalid);
        }
        let parent = path.parent().ok_or(invalid)?;
        let name = path.file_name().ok_or(invalid)?.as_encoded_bytes();
        if SIDECARS.iter().any(|suffix| {
            name.len()
                .checked_sub(suffix.len())
                .is_some_and(|offset| name[offset..].eq_ignore_ascii_case(suffix.as_bytes()))
        }) {
            return Err(invalid);
        }
        let directory = fs::symlink_metadata(parent).map_err(|_| invalid)?;
        if !directory.is_dir() || directory.mode() & 0o077 != 0 {
            return Err(invalid);
        }
        for entry in parent.ancestors() {
            let item = fs::symlink_metadata(entry).map_err(|_| invalid)?;
            if !item.is_dir() || item.mode() & 0o022 != 0 {
                return Err(invalid);
            }
        }
        let file = fs::symlink_metadata(path).map_err(|_| invalid)?;
        if !file.is_file()
            || file.nlink() != 1
            || file.uid() != directory.uid()
            || file.mode() & 0o077 != 0
            || file.len() > 4 * 1024 * 1024
        {
            return Err(invalid);
        }
        Ok(file)
    }

    fn check_sidecars(path: &Path, own_rollback: Option<&Metadata>) -> Check<()> {
        for suffix in SIDECARS {
            let mut sidecar = path.as_os_str().to_os_string();
            sidecar.push(suffix);
            match fs::symlink_metadata(sidecar) {
                Err(error) if error.kind() == ErrorKind::NotFound => {}
                Ok(journal)
                    if suffix == "-journal"
                        && own_rollback.is_some_and(|db| {
                            journal.is_file()
                                && journal.uid() == db.uid()
                                && journal.nlink() == 1
                                && journal.mode() & 0o077 == 0
                        }) => {}
                _ => return Err("expected no SQLite journal or WAL sidecars"),
            }
        }
        Ok(())
    }

    fn require_same_file(path: &Path, pinned: &Metadata) -> Check<()> {
        if !same(&private_file(path)?, pinned) {
            return Err("SQLite file identity changed");
        }
        check_sidecars(path, None)
    }

    fn check_header(file: &File, pinned: &Metadata) -> Check<()> {
        if pinned.len() == 0 {
            return Ok(());
        }
        let mut header = [0; 20];
        file.read_exact_at(&mut header, 0)
            .map_err(|_| "unrecognized SQLite header")?;
        if &header[..16] != b"SQLite format 3\0" || header[18..20] != [1, 1] {
            return Err("expected a standalone rollback-journal SQLite file");
        }
        Ok(())
    }

    fn connect(path: &Path, flag: OpenFlags) -> Check<Connection> {
        let db = sql(Connection::open_with_flags(
            path,
            flag | OpenFlags::SQLITE_OPEN_NOFOLLOW,
        ))?;
        sql(db.busy_timeout(Duration::from_secs(1)))?;
        Ok(db)
    }

    fn layout(db: &Connection) -> Check<Layout> {
        let mut query = sql(db.prepare(
            "SELECT type,substr(name,1,256),substr(tbl_name,1,256),substr(sql,1,32769)
             FROM sqlite_schema ORDER BY type,name LIMIT 65",
        ))?;
        let rows = sql(query.query_map([], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
        }))?;
        sql(rows.collect())
    }

    fn inspect(db: &Connection) -> Check<Layout> {
        let mode = sql(db.query_row("PRAGMA journal_mode", [], |row| row.get::<_, String>(0)))?;
        let application =
            sql(db.query_row("PRAGMA application_id", [], |row| row.get::<_, i64>(0)))?;
        let version = sql(db.query_row("PRAGMA user_version", [], |row| row.get::<_, i64>(0)))?;
        if mode != "delete" || application != 0 || version != 0 {
            return Err("unrecognized SQLite journal or header settings");
        }
        layout(db)
    }

    fn row_data(db: &Connection, table: &str) -> Check<Vec<Vec<Value>>> {
        let mut query = sql(db.prepare(&format!("SELECT * FROM {table} LIMIT 2")))?;
        let cols = query.column_count();
        let rows = sql(query.query_map([], |row| (0..cols).map(|i| row.get(i)).collect()))?;
        sql(rows.collect())
    }

    fn pristine(db: &Connection, actual: &Layout, reference: &Connection) -> Check<bool> {
        if actual != &layout(reference)? {
            return Ok(false);
        }
        // Table names here are taken only from the exact reference catalog.
        for (_, name, _, _) in actual
            .iter()
            .filter(|(kind, name, _, _)| kind == "table" && name.starts_with("axis_"))
        {
            if STATE_TABLES.contains(&name.as_str()) {
                if row_data(db, name)? != row_data(reference, name)? {
                    return Ok(false);
                }
            } else if sql(db.query_row(
                &format!("SELECT EXISTS(SELECT 1 FROM {name})"),
                [],
                |row| row.get::<_, bool>(0),
            ))? {
                return Ok(false);
            }
        }
        Ok(true)
    }

    pub(super) fn initialize(path: &Path) -> Check<&'static str> {
        let original = private_file(path)?;
        check_sidecars(path, None)?;
        let held = File::open(path).map_err(|_| "cannot hold the existing SQLite file")?;
        let pinned = held
            .metadata()
            .map_err(|_| "cannot inspect the held SQLite file")?;
        if !same(&original, &pinned) {
            return Err("SQLite file identity changed");
        }
        require_same_file(path, &pinned)?;
        check_header(&held, &pinned)?;
        let reference = sql(Connection::open_in_memory())?;
        sql(reference.execute_batch(COLD_SQL))?;
        let refusal = "existing database is not the pristine AXIS initialization";

        if pinned.len() != 0 {
            let mut reader = connect(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
            let read = sql(reader.transaction())?;
            let actual = inspect(&read)?;
            if !actual.is_empty() {
                if !pristine(&read, &actual, &reference)? {
                    return Err(refusal);
                }
                sql(read.rollback())?;
                drop(reader);
                require_same_file(path, &pinned)?;
                return Ok("unchanged");
            }
        }

        require_same_file(path, &pinned)?;
        let mut writer = connect(path, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
        require_same_file(path, &pinned)?;
        let tx = sql(writer.transaction_with_behavior(TransactionBehavior::Immediate))?;
        if !same(&private_file(path)?, &pinned) {
            return Err("SQLite file identity changed");
        }
        // BEGIN on a zero-byte file can create this connection's own
        // rollback journal. The private file had no sidecars before BEGIN.
        check_sidecars(path, (pinned.len() == 0).then_some(&pinned))?;
        if !inspect(&tx)?.is_empty() {
            return Err(refusal);
        }
        sql(tx.execute_batch(COLD_SQL))?;
        if !pristine(&tx, &inspect(&tx)?, &reference)? {
            return Err("AXIS SQLite verification failed before commit");
        }
        tx.commit()
            .map_err(|_| "AXIS SQLite commit outcome requires observation")?;
        drop(writer);
        require_same_file(path, &pinned)
            .map_err(|_| "AXIS SQLite commit outcome requires observation")?;
        Ok("initialized")
    }
}
