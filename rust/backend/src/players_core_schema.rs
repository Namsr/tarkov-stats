//! Fresh cross-section storage only. No HTTP or collector opens invoke this.
use rusqlite::{Connection, OpenFlags, TransactionBehavior};
use std::{error::Error, fs, io::ErrorKind, path::Path};

const PROFILE_COLUMNS: &str = "
  nickname TEXT, side TEXT, prestige INTEGER DEFAULT 0, level INTEGER DEFAULT 0,
  experience INTEGER DEFAULT 0, hours REAL DEFAULT 0, bracket_key TEXT,
  total_raids INTEGER DEFAULT 0, pmc_raids INTEGER DEFAULT 0, scav_raids INTEGER DEFAULT 0,
  survived INTEGER DEFAULT 0, deaths INTEGER DEFAULT 0, pmc_deaths INTEGER DEFAULT 0,
  total_kills INTEGER DEFAULT 0, killed_pmc INTEGER DEFAULT 0, pmc_killed_pmc INTEGER, run_through INTEGER DEFAULT 0,
  longest_win_streak INTEGER DEFAULT 0, kd_ratio REAL DEFAULT 0, pmc_kd_ratio REAL DEFAULT 0,
  survival_rate REAL DEFAULT 0, kills_per_raid REAL DEFAULT 0,
  pmc_survival_rate REAL DEFAULT 0, pmc_kills_per_raid REAL DEFAULT 0, achv_count INTEGER DEFAULT 0,
  achievements TEXT, profile_updated_at INTEGER DEFAULT 0, last_played_at INTEGER,
  risk_raids INTEGER, risk_deaths INTEGER, risk_survived INTEGER, risk_kills INTEGER, risk_killed_pmc INTEGER,
  risk_streak INTEGER, risk_prestige INTEGER, risk_parser_version INTEGER,
  pvp_stats_known INTEGER DEFAULT 0, pvp_stats_version INTEGER DEFAULT 0, fetched_at INTEGER NOT NULL";
const RANGE_PREFIX: &str = "hours, pmc_raids, pvp_stats_known, profile_updated_at, aid";
const COHORT_METRICS: &str = "kd_ratio, pmc_kd_ratio, kills_per_raid, pmc_survival_rate,
  pmc_kills_per_raid, longest_win_streak, level, pvp_stats_version, pmc_killed_pmc";
const AVG_METRICS: &str = "total_raids, scav_raids, survival_rate,
  kd_ratio, pmc_kd_ratio, kills_per_raid, total_kills, deaths,
  killed_pmc, run_through, longest_win_streak, achv_count, level, prestige, pmc_survival_rate";
const AVG_PVP: &str =
    "pvp_stats_known, profile_updated_at, hours, pmc_raids, aid, pmc_kd_ratio, killed_pmc";
const SIDECAR_SUFFIXES: &[&str] = &["-wal", "-shm", "-journal"];

fn create_schema(db: &Connection) -> rusqlite::Result<()> {
    db.execute_batch(&format!(
        "CREATE TABLE players (aid INTEGER PRIMARY KEY,{PROFILE_COLUMNS});
         CREATE TABLE mode_players (
           mode TEXT NOT NULL CHECK (mode IN ('pve', 'arena')),
           aid INTEGER NOT NULL,{PROFILE_COLUMNS}, stats_json TEXT NOT NULL,
           PRIMARY KEY (mode, aid)
         );
         CREATE TABLE excluded_players (
           aid INTEGER PRIMARY KEY, reason TEXT NOT NULL, created_at INTEGER NOT NULL
         );
         CREATE VIEW pve_players AS SELECT * FROM mode_players WHERE mode = 'pve';
         CREATE VIEW arena_players AS SELECT * FROM mode_players WHERE mode = 'arena';
         CREATE INDEX idx_players_cohort_regular ON players(pvp_stats_known, profile_updated_at, hours, pmc_raids);
         CREATE INDEX idx_players_profile_updated_at ON players(profile_updated_at);
         CREATE INDEX idx_players_nickname_nocase ON players(nickname COLLATE NOCASE);
         CREATE INDEX idx_players_regular_risk ON players(
           hours, pmc_raids, aid, risk_raids, risk_deaths, risk_survived, risk_kills, risk_killed_pmc, risk_streak, risk_prestige
         ) WHERE risk_raids > 0;
         CREATE INDEX idx_players_hours ON players(hours);
         CREATE INDEX idx_players_pmc_raids ON players(pmc_raids);"
    ))?;
    for (table, prefix) in [("players", ""), ("mode_players", "mode, ")] {
        db.execute_batch(&format!(
            "CREATE INDEX idx_{table}_bracket ON {table}({prefix}bracket_key);
             CREATE INDEX idx_{table}_cohort ON {table}({prefix}{RANGE_PREFIX}, {COHORT_METRICS});
             CREATE INDEX idx_{table}_average_range ON {table}({prefix}{RANGE_PREFIX}, {AVG_METRICS}, bracket_key);
             CREATE INDEX idx_{table}_average_pvp ON {table}({prefix}{AVG_PVP});"
        ))?;
    }
    for metric in AVG_METRICS.split(',').map(str::trim) {
        db.execute_batch(&format!(
            "CREATE INDEX idx_players_average_{metric} ON players({metric});
             CREATE INDEX idx_mode_players_average_{metric} ON mode_players(mode, {metric}, aid, profile_updated_at, pvp_stats_known);"
        ))?;
    }
    for range in ["hours", "pmc_raids"] {
        db.execute_batch(&format!(
            "CREATE INDEX idx_mode_players_{range} ON mode_players(mode, {range}, aid, profile_updated_at, pvp_stats_known);"
        ))?;
    }
    // Cold collectors require their saved index directories and Arena materialized
    // rows before any feed is fetched. New/empty staged files only; no warm DDL.
    db.execute_batch(include_str!("players_core_nightly_schema.sql"))?;
    db.execute_batch(include_str!("players_core_regular_risk_cold.sql"))?;
    Ok(())
}

fn initialize(path: &Path) -> Result<(), Box<dyn Error>> {
    // SQLite must see an absolute filename, never a relative :memory: or URI.
    let path = std::path::absolute(path)?;
    let name = path
        .file_name()
        .ok_or("players core path has no filename")?
        .as_encoded_bytes();
    if SIDECAR_SUFFIXES.iter().any(|suffix| {
        name[name.len().saturating_sub(suffix.len())..].eq_ignore_ascii_case(suffix.as_bytes())
    }) {
        return Err("players core filename must not be a SQLite sidecar".into());
    }
    // The operator must supply a private staging directory. Also reject
    // existing symlinks in the path (the SQLite open does not follow them).
    for parent in path
        .ancestors()
        .skip(1)
        .filter(|p| !p.as_os_str().is_empty())
    {
        if !parent.symlink_metadata()?.is_dir() {
            return Err("players core path must be in a real staging directory".into());
        }
    }
    for suffix in SIDECAR_SUFFIXES {
        let mut sidecar = path.as_os_str().to_os_string();
        sidecar.push(suffix);
        match fs::symlink_metadata(sidecar) {
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
            Ok(_) => return Err("players core path has an existing SQLite sidecar".into()),
        }
    }
    match path.symlink_metadata() {
        Ok(meta) if meta.is_file() && meta.len() == 0 => {
            #[cfg(not(unix))]
            return Err(
                "use a nonexistent players core path: existing file link count is unverified"
                    .into(),
            );
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt;
                if meta.nlink() != 1 {
                    return Err("players core path must not be a hard link".into());
                }
            }
        }
        Err(error) if error.kind() == ErrorKind::NotFound => {
            // Atomically reserve a new path without truncating another file.
            let mut options = fs::OpenOptions::new();
            options.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                options.mode(0o600);
            }
            options.open(&path)?;
        }
        Err(error) => return Err(error.into()),
        Ok(_) => return Err("players core path must be new or a zero-byte regular file".into()),
    }
    let mut db = Connection::open_with_flags(
        &path,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    // SQLite can reserve a logical first page on BEGIN IMMEDIATE without
    // writing it. Check the physical file and the schema under the lock.
    let meta = path.symlink_metadata()?;
    let empty: bool = tx.query_row("SELECT NOT EXISTS(SELECT 1 FROM sqlite_schema)", [], |r| {
        r.get(0)
    })?;
    if !meta.is_file() || meta.len() != 0 || !empty {
        return Err("players core database is not empty".into());
    }
    create_schema(&tx)?;
    tx.commit()?;
    Ok(())
}

pub(crate) fn run() -> i32 {
    let mut args = std::env::args_os().skip(2);
    let (Some(path), None) = (args.next(), args.next()) else {
        eprintln!("init-players-core-schema STAGED_SQLITE_PATH");
        return 2;
    };
    if let Err(error) = initialize(Path::new(&path)) {
        eprintln!("Players core initialization failed: {error}");
        return 1;
    }
    0
}
