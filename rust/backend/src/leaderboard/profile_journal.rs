//! An explicit, atomic takeover of the saved Regular/PvE/Arena change journal.
use rusqlite::{Connection, OpenFlags, OptionalExtension, TransactionBehavior};
use serde_json::{Value, json};
use std::{collections::BTreeSet, path::Path, time::Duration};

const DDL: &str = include_str!("profile_journal.sql");
const JOURNAL: &str = "leaderboard_profile_changes";
const EPOCH: &str = "leaderboard_native_journal_state";
const INDEX: &str = "idx_leaderboard_profile_changes_mode_change";
type Failure = Box<dyn std::error::Error>;

fn stored(db: &Connection, kind: &str, name: &str) -> rusqlite::Result<Option<String>> {
    db.query_row(
        "SELECT sql FROM sqlite_schema WHERE type=?1 AND name=?2",
        [kind, name],
        |row| row.get(0),
    )
    .optional()
}
fn normalized(ddl: &str) -> String {
    ddl.split_ascii_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .replacen(" IF NOT EXISTS ", " ", 1)
        .trim_end_matches(';')
        .to_owned()
}
fn check_source(db: &Connection) -> Result<(), Failure> {
    let common = [
        "aid",
        "nickname",
        "profile_updated_at",
        "pmc_killed_pmc",
        "pmc_deaths",
        "pmc_raids",
        "hours",
        "last_played_at",
        "pvp_stats_known",
        "pvp_stats_version",
        "prestige",
        "fetched_at",
    ];
    for (table, extra) in [
        ("players", &[][..]),
        ("mode_players", &["mode", "stats_json"][..]),
    ] {
        let mut stmt = db.prepare("SELECT name FROM pragma_table_info(?1)")?;
        let columns = stmt
            .query_map([table], |row| row.get::<_, String>(0))?
            .collect::<rusqlite::Result<BTreeSet<_>>>()?;
        if common
            .iter()
            .chain(extra)
            .any(|name| !columns.contains(*name))
        {
            return Err(format!(
                "cannot install leaderboard journal: {table} has an incompatible saved schema"
            )
            .into());
        }
    }
    Ok(())
}
pub(super) fn checked_revision(db: &Connection) -> Result<i64, Failure> {
    let Some(table) = stored(db, "table", JOURNAL)? else {
        return Err(
            "prepare the source with install-leaderboard-profile-journal before refreshing".into(),
        );
    };
    let mut blocks = DDL.split("-- trigger:\n");
    let definition = blocks
        .next()
        .and_then(|block| block.split_once('\n'))
        .and_then(|(_, sql)| sql.split_once(';'))
        .ok_or("missing native leaderboard journal definitions")?
        .0;
    if normalized(&table) != normalized(definition) {
        return Err("refresh requires the current leaderboard profile journal schema".into());
    }
    for ddl in blocks {
        let name = trigger_name(ddl)?;
        if stored(db, "trigger", name)?
            .as_deref()
            .is_none_or(|sql| normalized(sql) != normalized(ddl))
        {
            return Err(
                "repair stale triggers with install-leaderboard-profile-journal before refreshing"
                    .into(),
            );
        }
    }
    epoch(db)
}
fn trigger_name(ddl: &str) -> Result<&str, Failure> {
    ddl.strip_prefix("CREATE TRIGGER IF NOT EXISTS ")
        .and_then(|part| part.split_ascii_whitespace().next())
        .filter(|name| {
            name.starts_with("trg_") && name.bytes().all(|c| c.is_ascii_lowercase() || c == b'_')
        })
        .ok_or_else(|| "invalid native leaderboard journal trigger definition".into())
}
fn epoch(db: &Connection) -> Result<i64, Failure> {
    if stored(db, "table", EPOCH)?.is_some() {
        let revision = db.query_row(
            "SELECT revision FROM leaderboard_native_journal_state WHERE singleton=1",
            [],
            |row| row.get::<_, i64>(0),
        )?;
        if revision < 1 {
            return Err("invalid leaderboard journal revision".into());
        }
        Ok(revision)
    } else {
        Ok(0)
    }
}
fn install(path: &Path) -> Result<Value, Failure> {
    if !path.is_file() {
        return Err("leaderboard journal requires an existing players SQLite database".into());
    }
    let mut db = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    db.busy_timeout(Duration::from_secs(5))?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    check_source(&tx)?;
    let mut blocks = DDL.split("-- trigger:\n");
    let schema = blocks
        .next()
        .ok_or("missing native leaderboard journal schema")?;
    let (_, statements) = schema
        .split_once('\n')
        .ok_or("missing native leaderboard journal definitions")?;
    let (definition, index) = statements
        .split_once(';')
        .ok_or("missing native leaderboard journal index")?;
    let current = stored(&tx, "table", JOURNAL)?;
    if current
        .as_deref()
        .is_some_and(|sql| normalized(sql) != normalized(definition))
    {
        return Err("existing leaderboard change journal schema is incompatible".into());
    }
    let created = current.is_none();
    let old_index = stored(&tx, "index", INDEX)?;
    let repair_index = old_index
        .as_deref()
        .is_some_and(|sql| normalized(sql) != normalized(index));
    if repair_index {
        tx.execute_batch("DROP INDEX idx_leaderboard_profile_changes_mode_change")?;
    }
    if created || old_index.is_none() || repair_index {
        tx.execute_batch(schema)?;
    }
    let mut updated = Vec::new();
    for ddl in blocks {
        let name = trigger_name(ddl)?;
        let old = stored(&tx, "trigger", name)?;
        if old
            .as_deref()
            .is_some_and(|old| normalized(old) == normalized(ddl))
        {
            continue;
        }
        if old.is_some() {
            tx.execute_batch(&format!("DROP TRIGGER {name}"))?;
        }
        tx.execute_batch(ddl)?;
        updated.push(name);
    }
    // A changed/missing trigger may have lost journal entries before installation.
    // Mark this atomically with the repair so a later scheduler can require a full
    // rebuild rather than trusting its pre-repair incremental cursor.
    let full_rebuild_required = created || !updated.is_empty();
    if full_rebuild_required {
        tx.execute_batch("CREATE TABLE IF NOT EXISTS leaderboard_native_journal_state (
            singleton INTEGER PRIMARY KEY CHECK(singleton=1), revision INTEGER NOT NULL CHECK(revision>=1)
        ); INSERT INTO leaderboard_native_journal_state VALUES (1,1)
        ON CONFLICT(singleton) DO UPDATE SET revision=revision+1;")?;
    }
    let revision = epoch(&tx)?;
    tx.commit()?;
    Ok(
        json!({"journalCreated":created,"indexChanged":old_index.is_none()||repair_index,
        "updatedTriggers":updated,"journalRevision":revision,"fullRebuildRequired":full_rebuild_required}),
    )
}
pub(crate) fn run() -> i32 {
    let mut args = std::env::args_os().skip(2);
    let (Some(path), None) = (args.next(), args.next()) else {
        eprintln!("install-leaderboard-profile-journal EXISTING_PLAYERS_SQLITE");
        return 2;
    };
    match install(Path::new(&path)) {
        Ok(v) => {
            println!("{v}");
            0
        }
        Err(e) => {
            eprintln!("leaderboard profile journal unchanged: {e}");
            1
        }
    }
}
