//! Atomic takeover of the saved profile journals, using the existing triggers and revisions.
use rusqlite::{Connection, OpenFlags, OptionalExtension, TransactionBehavior};
use serde_json::{Value, json};
use std::{collections::BTreeSet, path::Path, time::Duration};

type Failure = Box<dyn std::error::Error>;

#[derive(Clone, Copy)]
pub(super) enum Journal {
    Standard,
    Seasonal,
}
struct Definition {
    ddl: &'static str,
    table: &'static str,
    index: &'static str,
    state: &'static str,
    command: &'static str,
}
impl Journal {
    fn definition(self) -> Definition {
        match self {
            Self::Standard => Definition {
                ddl: include_str!("profile_journal.sql"),
                table: "leaderboard_profile_changes",
                index: "idx_leaderboard_profile_changes_mode_change",
                state: "leaderboard_native_journal_state",
                command: "install-leaderboard-profile-journal",
            },
            Self::Seasonal => Definition {
                ddl: include_str!("seasonal_journal.sql"),
                table: "leaderboard_seasonal_profile_changes",
                index: "idx_leaderboard_seasonal_changes_cycle_change",
                state: "leaderboard_native_seasonal_journal_state",
                command: "install-leaderboard-seasonal-journal",
            },
        }
    }
}
fn stored_in(
    db: &Connection,
    arena: bool,
    kind: &str,
    name: &str,
) -> rusqlite::Result<Option<String>> {
    let schema = if arena { "players_db" } else { "main" };
    db.query_row(
        &format!("SELECT sql FROM {schema}.sqlite_schema WHERE type=?1 AND name=?2"),
        [kind, name],
        |row| row.get(0),
    )
    .optional()
}
fn stored(db: &Connection, kind: &str, name: &str) -> rusqlite::Result<Option<String>> {
    stored_in(db, false, kind, name)
}
fn normalized(ddl: &str) -> String {
    ddl.split_ascii_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .replacen(" IF NOT EXISTS ", " ", 1)
        .trim_end_matches(';')
        .to_owned()
}
fn check_source(db: &Connection, journal: Journal) -> Result<(), Failure> {
    let common = [
        "aid",
        "nickname",
        "profile_updated_at",
        "pmc_killed_pmc",
        "pmc_deaths",
        "pmc_raids",
        "pvp_stats_version",
    ];
    let standard = [
        "hours",
        "last_played_at",
        "pvp_stats_known",
        "prestige",
        "fetched_at",
    ];
    let mut mode = standard.to_vec();
    mode.extend(["mode", "stats_json"]);
    let seasonal = [
        "mode",
        "cycle_id",
        "last_seen_at",
        "last_access_at",
        "leaderboard_activity_at",
        "lifetime_pvp_hours",
        "confirmed_banned",
    ];
    let prestige = ["mode", "cycle_id", "aid", "prestige", "captured_at"];
    let targets = match journal {
        Journal::Standard => [
            (
                "players",
                common.iter().chain(&standard).copied().collect::<Vec<_>>(),
            ),
            (
                "mode_players",
                common.iter().chain(&mode).copied().collect::<Vec<_>>(),
            ),
        ],
        Journal::Seasonal => [
            (
                "player_profiles",
                common.iter().chain(&seasonal).copied().collect(),
            ),
            ("progression_snapshots", prestige.to_vec()),
        ],
    };
    for (table, required) in targets {
        let mut stmt = db.prepare("SELECT name FROM pragma_table_info(?1)")?;
        let columns = stmt
            .query_map([table], |row| row.get::<_, String>(0))?
            .collect::<rusqlite::Result<BTreeSet<_>>>()?;
        if required.into_iter().any(|name| !columns.contains(name)) {
            return Err(format!(
                "cannot install leaderboard journal: {table} has an incompatible saved schema"
            )
            .into());
        }
    }
    Ok(())
}
pub(super) fn checked_revision(db: &Connection, journal: Journal) -> Result<i64, Failure> {
    checked_revision_in(db, journal, false)
}
pub(super) fn checked_arena_revision(db: &Connection) -> Result<i64, Failure> {
    checked_revision_in(db, Journal::Standard, true)
}
fn checked_revision_in(db: &Connection, journal: Journal, arena: bool) -> Result<i64, Failure> {
    let spec = journal.definition();
    let Some(table) = stored_in(db, arena, "table", spec.table)? else {
        return Err(format!("prepare the source with {} before refreshing", spec.command).into());
    };
    let mut blocks = spec.ddl.split("-- trigger:\n");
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
        if stored_in(db, arena, "trigger", name)?
            .as_deref()
            .is_none_or(|sql| normalized(sql) != normalized(ddl))
        {
            return Err(format!(
                "repair stale triggers with {} before refreshing",
                spec.command
            )
            .into());
        }
    }
    epoch(db, spec.state, arena)
}
fn trigger_name(ddl: &str) -> Result<&str, Failure> {
    ddl.strip_prefix("CREATE TRIGGER IF NOT EXISTS ")
        .and_then(|part| part.split_ascii_whitespace().next())
        .filter(|name| {
            (name.starts_with("trg_") || name.starts_with("leaderboard_seasonal_"))
                && name.bytes().all(|c| c.is_ascii_lowercase() || c == b'_')
        })
        .ok_or_else(|| "invalid native leaderboard journal trigger definition".into())
}
fn epoch(db: &Connection, state: &str, arena: bool) -> Result<i64, Failure> {
    let schema = if arena { "players_db" } else { "main" };
    if stored_in(db, arena, "table", state)?.is_some() {
        let revision = db.query_row(
            &format!("SELECT revision FROM {schema}.{state} WHERE singleton=1"),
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
fn install(path: &Path, journal: Journal) -> Result<Value, Failure> {
    let spec = journal.definition();
    if !path.is_file() {
        return Err("leaderboard journal requires an existing source SQLite database".into());
    }
    let mut db = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    db.busy_timeout(Duration::from_secs(5))?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    check_source(&tx, journal)?;
    let mut blocks = spec.ddl.split("-- trigger:\n");
    let schema = blocks
        .next()
        .ok_or("missing native leaderboard journal schema")?;
    let (_, statements) = schema
        .split_once('\n')
        .ok_or("missing native leaderboard journal definitions")?;
    let (definition, index) = statements
        .split_once(';')
        .ok_or("missing native leaderboard journal index")?;
    let current = stored(&tx, "table", spec.table)?;
    if current
        .as_deref()
        .is_some_and(|sql| normalized(sql) != normalized(definition))
    {
        return Err("existing leaderboard change journal schema is incompatible".into());
    }
    let created = current.is_none();
    let old_index = stored(&tx, "index", spec.index)?;
    let repair_index = old_index
        .as_deref()
        .is_some_and(|sql| normalized(sql) != normalized(index));
    if repair_index {
        tx.execute_batch(&format!("DROP INDEX {}", spec.index))?;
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
        let state = spec.state;
        tx.execute_batch(&format!("CREATE TABLE IF NOT EXISTS {state} (
            singleton INTEGER PRIMARY KEY CHECK(singleton=1), revision INTEGER NOT NULL CHECK(revision>=1)
        ); INSERT INTO {state} VALUES (1,1)
        ON CONFLICT(singleton) DO UPDATE SET revision=revision+1;"))?;
    }
    let revision = epoch(&tx, spec.state, false)?;
    tx.commit()?;
    Ok(
        json!({"journalCreated":created,"indexChanged":old_index.is_none()||repair_index,
        "updatedTriggers":updated,"journalRevision":revision,"fullRebuildRequired":full_rebuild_required}),
    )
}
pub(crate) fn run(seasonal: bool) -> i32 {
    let journal = if seasonal {
        Journal::Seasonal
    } else {
        Journal::Standard
    };
    let mut args = std::env::args_os().skip(2);
    let (Some(path), None) = (args.next(), args.next()) else {
        eprintln!("{} EXISTING_SOURCE_SQLITE", journal.definition().command);
        return 2;
    };
    match install(Path::new(&path), journal) {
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
