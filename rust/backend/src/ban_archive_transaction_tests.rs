use rusqlite::{Connection, TransactionBehavior, params};

fn publish_fixture(
    db: &mut Connection,
    fail_on_progression_exclusion: bool,
) -> rusqlite::Result<()> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    tx.execute("INSERT INTO bans VALUES (42)", [])?;
    tx.execute(
        "INSERT INTO history SELECT aid, banned FROM progression.profiles WHERE aid=42",
        [],
    )?;
    tx.execute("INSERT INTO players.exclusions VALUES (42)", [])?;
    tx.execute("UPDATE progression.profiles SET banned=1 WHERE aid=42", [])?;
    // The injected late constraint failure occurs after both other schemas have changed.
    tx.execute(
        "INSERT INTO progression.exclusions VALUES (42, ?1)",
        params![if fail_on_progression_exclusion { 0 } else { 1 }],
    )?;
    tx.commit()
}

#[test]
fn archive_and_both_exclusions_rollback_on_late_failure() -> rusqlite::Result<()> {
    let mut db = Connection::open_in_memory()?;
    db.execute_batch(
        "ATTACH ':memory:' AS players;
         ATTACH ':memory:' AS progression;
         CREATE TABLE bans(aid INTEGER PRIMARY KEY);
         CREATE TABLE history(aid INTEGER PRIMARY KEY, old_banned INTEGER NOT NULL);
         CREATE TABLE players.exclusions(aid INTEGER PRIMARY KEY);
         CREATE TABLE progression.profiles(aid INTEGER PRIMARY KEY, banned INTEGER NOT NULL);
         CREATE TABLE progression.exclusions(aid INTEGER PRIMARY KEY, reason INTEGER CHECK(reason=1));
         INSERT INTO progression.profiles VALUES(42,0),(7,0);",
    )?;
    let state = |db: &Connection| {
        db.query_row(
            "SELECT (SELECT count(*) FROM bans),
                    (SELECT count(*) FROM history),
                    (SELECT count(*) FROM players.exclusions),
                    (SELECT count(*) FROM progression.exclusions),
                    (SELECT banned FROM progression.profiles WHERE aid=42),
                    (SELECT banned FROM progression.profiles WHERE aid=7)",
            [],
            |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, i64>(2)?,
                    r.get::<_, i64>(3)?,
                    r.get::<_, i64>(4)?,
                    r.get::<_, i64>(5)?,
                ))
            },
        )
    };
    let err = publish_fixture(&mut db, true).unwrap_err();
    assert_eq!(
        err.sqlite_error_code(),
        Some(rusqlite::ErrorCode::ConstraintViolation)
    );
    assert_eq!(state(&db)?, (0, 0, 0, 0, 0, 0));
    publish_fixture(&mut db, false)?;
    assert_eq!(state(&db)?, (1, 1, 1, 1, 1, 0));
    assert_eq!(
        db.query_row("SELECT old_banned FROM history", [], |r| r.get::<_, i64>(0))?,
        0
    );
    Ok(())
}

#[cfg(unix)]
mod unix_identity {
    use std::{collections::HashSet, fs, io, os::unix::fs::MetadataExt, path::Path};

    fn distinct_regular_files(paths: [&Path; 4]) -> io::Result<bool> {
        let mut inodes = HashSet::with_capacity(paths.len());
        for path in paths {
            let metadata = fs::symlink_metadata(path)?;
            if !metadata.is_file() || !inodes.insert((metadata.dev(), metadata.ino())) {
                return Ok(false);
            }
        }
        Ok(true)
    }

    struct Scratch(std::path::PathBuf);

    impl Drop for Scratch {
        fn drop(&mut self) {
            for name in [
                "stage",
                "bans",
                "players",
                "progression",
                "alias",
                "symlink",
            ] {
                let _ = fs::remove_file(self.0.join(name));
            }
            let _ = fs::remove_dir(&self.0);
        }
    }

    fn scratch() -> io::Result<Scratch> {
        use std::{
            ffi::{CStr, CString},
            os::unix::ffi::{OsStrExt, OsStringExt},
        };
        let pattern = std::env::temp_dir().join("tarkov-archive-identity-XXXXXX");
        let mut bytes = CString::new(pattern.as_os_str().as_bytes())
            .map_err(|_| io::ErrorKind::InvalidInput)?
            .into_bytes_with_nul();
        // mkdtemp mutates the owned C string and atomically creates a mode-0700 directory.
        let ptr = unsafe { libc::mkdtemp(bytes.as_mut_ptr().cast()) };
        if ptr.is_null() {
            return Err(io::Error::last_os_error());
        }
        let path = unsafe { CStr::from_ptr(ptr) }.to_bytes().to_vec();
        Ok(Scratch(std::ffi::OsString::from_vec(path).into()))
    }

    #[test]
    fn four_distinct_names_must_not_alias_a_database() -> io::Result<()> {
        let dir = scratch()?;
        let root = &dir.0;
        let paths = ["stage", "bans", "players", "progression"].map(|leaf| root.join(leaf));
        for path in &paths {
            fs::File::create_new(path)?;
        }
        assert!(distinct_regular_files(
            paths.each_ref().map(|p| p.as_path())
        )?);
        let alias = root.join("alias");
        fs::hard_link(&paths[0], &alias)?;
        assert!(!distinct_regular_files([
            &paths[0], &paths[1], &paths[2], &alias
        ])?);
        let symlink = root.join("symlink");
        std::os::unix::fs::symlink(&paths[3], &symlink)?;
        assert!(!distinct_regular_files([
            &paths[0], &paths[1], &paths[2], &symlink
        ])?);
        Ok(())
    }
}
