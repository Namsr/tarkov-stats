//! Saved Regular PvP and PvE source rows, with exact player masks and no upstream fetch.
use super::candidate::Source;
use crate::arena;
use rusqlite::{Connection, OpenFlags, Row, types::ValueRef};
use std::{
    collections::HashSet,
    io::{self, Write},
    time::Duration,
};

#[derive(Clone, Copy)]
pub(super) enum Mode {
    Regular,
    Pve,
}
impl Mode {
    pub fn parse(token: &str) -> Option<Self> {
        match token {
            "regular" => Some(Self::Regular),
            "pve" => Some(Self::Pve),
            _ => None,
        }
    }
    pub fn name(self) -> &'static str {
        match self {
            Self::Regular => "regular",
            Self::Pve => "pve",
        }
    }
    fn table(self) -> &'static str {
        match self {
            Self::Regular => "players",
            Self::Pve => "mode_players",
        }
    }
}
pub(super) fn numeric(row: &Row<'_>, column: &str) -> rusqlite::Result<Option<f64>> {
    Ok(match row.get_ref(column)? {
        ValueRef::Null | ValueRef::Blob(_) => None,
        ValueRef::Integer(i) => Some(i as f64),
        ValueRef::Real(v) => Some(v),
        ValueRef::Text(s) => std::str::from_utf8(s).ok().and_then(arena::number),
    }
    .filter(|n| n.is_finite()))
}
pub(super) fn optional(row: &Row<'_>, column: &str) -> rusqlite::Result<Option<f64>> {
    Ok(numeric(row, column)?.filter(|n| *n >= 0.0))
}
pub(super) fn count(row: &Row<'_>, column: &str) -> rusqlite::Result<Option<f64>> {
    Ok(optional(row, column)?.filter(|n| n.fract() == 0.0 && *n <= 9_007_199_254_740_991.0))
}
pub(super) fn integer(row: &Row<'_>, column: &str) -> rusqlite::Result<i64> {
    let n = numeric(row, column)?.unwrap_or(0.0);
    if n.fract() != 0.0 || n.abs() > 9_007_199_254_740_991.0 {
        return Err(rusqlite::Error::InvalidQuery);
    }
    Ok(n as i64)
}
fn source(row: &Row<'_>) -> rusqlite::Result<Source> {
    let version = integer(row, "pvp_stats_version")?;
    let known = version >= 1 && numeric(row, "pvp_stats_known")? == Some(1.0);
    let at = optional(row, "activity_at")?;
    Ok(Source {
        aid: integer(row, "aid")?,
        nickname: row
            .get::<_, Option<String>>("nickname")?
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "Unknown".into()),
        source_updated_at: integer(row, "profile_updated_at")?,
        source_revision: Some(integer(row, "source_revision")?),
        parser_version: version,
        activity_at: at.map(|t| t as i64),
        activity_source: at.map(|_| "skill".into()),
        matches: if known {
            count(row, "pmc_raids")?
        } else {
            None
        },
        kills: if known {
            count(row, "exact_kills")?
        } else {
            None
        },
        deaths: if known {
            count(row, "pmc_deaths")?
        } else {
            None
        },
        hours: optional(row, "hours")?,
        current_arp: None,
        best_arp: None,
        prestige: count(row, "prestige")?,
    })
}
fn prepare(db: &Connection, mode: Mode, by_aid: bool) -> rusqlite::Result<rusqlite::Statement<'_>> {
    let table = mode.table();
    let mut column_sql = db.prepare(&format!("PRAGMA table_info({table})"))?;
    let columns = column_sql
        .query_map([], |r| r.get::<_, String>(1))?
        .collect::<rusqlite::Result<HashSet<_>>>()?;
    let exact = if columns.contains("pmc_killed_pmc") {
        "p.pmc_killed_pmc"
    } else if matches!(mode, Mode::Pve) {
        "json_extract(p.stats_json,'$.pmcKilledPmc')"
    } else {
        "NULL"
    };
    let played = if columns.contains("last_played_at") {
        "p.last_played_at"
    } else if matches!(mode, Mode::Pve) {
        "json_extract(p.stats_json,'$.lastPlayedAt')"
    } else {
        "NULL"
    };
    let version = if columns.contains("pvp_stats_version") {
        "p.pvp_stats_version"
    } else if matches!(mode, Mode::Pve) {
        "COALESCE(json_extract(p.stats_json,'$.pvpStatsVersion'),0)"
    } else {
        "0"
    };
    let prestige = if columns.contains("prestige") {
        "p.prestige"
    } else {
        "NULL"
    };
    let journal=db.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='leaderboard_profile_changes')",
        [],|r|r.get::<_,bool>(0))?;
    let revision = if journal {
        format!(
            "(SELECT c.revision FROM leaderboard_profile_changes c WHERE c.mode='{}' AND c.aid=p.aid)",
            mode.name()
        )
    } else {
        "0".into()
    };
    let only_mode = if matches!(mode, Mode::Pve) {
        "p.mode='pve' AND"
    } else {
        ""
    };
    let only_aid = if by_aid { "AND p.aid=?1" } else { "" };
    let sql=format!("SELECT p.aid,p.nickname,p.profile_updated_at,{exact} AS exact_kills,p.pmc_deaths,p.pmc_raids,p.hours,
        {played} AS activity_at,p.pvp_stats_known,{version} AS pvp_stats_version,COALESCE({revision},0) AS source_revision,
        {prestige} AS prestige FROM {table} AS p WHERE {only_mode}
        NOT EXISTS (SELECT 1 FROM excluded_players e WHERE e.aid=p.aid) {only_aid} ORDER BY p.aid");
    db.prepare(&sql)
}
pub(super) fn each<E>(
    db: &Connection,
    mode: Mode,
    aid: Option<i64>,
    mut row: impl FnMut(Source) -> Result<(), E>,
) -> Result<(), E>
where
    E: From<rusqlite::Error>,
{
    let mut statement = prepare(db, mode, aid.is_some())?;
    let mut rows = statement.query(rusqlite::params_from_iter(aid))?;
    while let Some(record) = rows.next()? {
        row(source(record)?)?;
    }
    Ok(())
}
pub(super) fn each_change<E>(
    db: &Connection,
    mode: Mode,
    after: i64,
    until: i64,
    mut emit: impl FnMut(i64, Option<Source>) -> Result<(), E>,
) -> Result<(), E>
where
    E: From<rusqlite::Error>,
{
    use rusqlite::OptionalExtension;
    let mut changes = db.prepare(
        "SELECT aid FROM leaderboard_profile_changes
        WHERE mode=?1 AND change_id>?2 AND change_id<=?3 ORDER BY change_id",
    )?;
    let mut ids = changes.query(rusqlite::params![mode.name(), after, until])?;
    let mut lookup = prepare(db, mode, true)?;
    while let Some(record) = ids.next()? {
        let aid = record.get::<_, i64>(0)?;
        emit(aid, lookup.query_row([aid], source).optional()?)?;
    }
    Ok(())
}
pub(crate) fn run() -> i32 {
    let mut args = std::env::args_os().skip(2);
    let mode = args.next().and_then(|v| Mode::parse(v.to_str()?));
    let path = args.next();
    let raw = args.next();
    let aid = raw
        .as_ref()
        .and_then(|v| v.to_str())
        .and_then(|s| s.parse::<i64>().ok())
        .filter(|n| (1..=9_007_199_254_740_991).contains(n));
    let (Some(mode), Some(path)) = (mode, path) else {
        eprintln!("read-leaderboard-standard-source MODE SQLITE_PATH [AID]");
        return 2;
    };
    if raw.is_some() && aid.is_none() || args.next().is_some() {
        eprintln!("invalid leaderboard account selection");
        return 2;
    }
    let result = (|| -> Result<(), Box<dyn std::error::Error>> {
        let db = Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        db.busy_timeout(Duration::from_millis(250))?;
        let mut output = io::BufWriter::new(io::stdout().lock());
        each(&db, mode, aid, |row| {
            serde_json::to_writer(&mut output, &row)?;
            output.write_all(b"\n")?;
            Ok::<_, Box<dyn std::error::Error>>(())
        })?;
        output.flush()?;
        Ok(())
    })();
    match result {
        Ok(()) => 0,
        Err(error) => {
            eprintln!("leaderboard source unavailable: {error}");
            1
        }
    }
}
