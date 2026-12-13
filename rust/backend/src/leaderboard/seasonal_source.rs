//! Saved Seasonal candidates with global and cycle-local exclusions.
use super::{
    candidate::Source,
    standard_source::{count, integer, numeric, optional},
};
use rusqlite::{Connection, OpenFlags, Row};
use std::{
    collections::BTreeSet,
    io::{self, Write},
    path::Path,
    time::Duration,
};

type Failure = Box<dyn std::error::Error>;

fn candidate(r: &Row<'_>) -> rusqlite::Result<Source> {
    let known = numeric(r, "pvp_stats_version")?.is_some_and(|version| version >= 1.0);
    let at = optional(r, "activity_at")?;
    Ok(Source {
        aid: integer(r, "aid")?,
        nickname: r
            .get::<_, Option<String>>("nickname")?
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "Unknown".into()),
        source_updated_at: integer(r, "profile_updated_at")?,
        source_revision: Some(integer(r, "source_revision")?),
        parser_version: integer(r, "parser_version")?,
        activity_at: at.map(|t| t as i64),
        activity_source: at.map(|_| "skill".into()),
        matches: if known { count(r, "pmc_raids")? } else { None },
        kills: if known {
            count(r, "exact_kills")?
        } else {
            None
        },
        deaths: if known { count(r, "pmc_deaths")? } else { None },
        hours: optional(r, "hours")?,
        current_arp: None,
        best_arp: None,
        prestige: count(r, "prestige")?,
    })
}
pub(super) fn connect(source: &Path, players: &Path) -> Result<Connection, Failure> {
    if !source.is_file()
        || !players.is_file()
        || source.canonicalize()? == players.canonicalize()?
    {
        return Err(
            "seasonal leaderboard requires distinct existing progression and players databases"
                .into(),
        );
    }
    let db = Connection::open_with_flags(
        source,
        OpenFlags::SQLITE_OPEN_READ_ONLY
            | OpenFlags::SQLITE_OPEN_URI
            | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    db.busy_timeout(Duration::from_secs(5))?;
    let absolute = std::path::absolute(players)?;
    let mut uri =
        url::Url::from_file_path(absolute).map_err(|_| "invalid players database path")?;
    uri.query_pairs_mut().append_pair("mode", "ro");
    db.execute("ATTACH DATABASE ?1 AS players_db", [uri.as_str()])?;
    db.pragma_update(None, "query_only", true)?;
    Ok(db)
}
fn exists(db: &Connection, name: &str) -> rusqlite::Result<bool> {
    db.query_row(
        "SELECT EXISTS(SELECT 1 FROM main.sqlite_schema WHERE type='table' AND name=?1)",
        [name],
        |r| r.get(0),
    )
}
fn prepare(db: &Connection, by_aid: bool) -> rusqlite::Result<rusqlite::Statement<'_>> {
    let mut stmt = db.prepare("PRAGMA main.table_info(player_profiles)")?;
    let columns = stmt
        .query_map([], |r| r.get::<_, String>(1))?
        .collect::<rusqlite::Result<BTreeSet<_>>>()?;
    let field = |name: &str, fallback: &str| {
        if columns.contains(name) {
            format!("p.{name}")
        } else {
            fallback.to_owned()
        }
    };
    let kills = field("pmc_killed_pmc", "NULL");
    let v = field("pvp_stats_version", "0");
    let parsed = field("pvp_stats_parser_version", "0");
    let activity = field("leaderboard_activity_at", "NULL");
    let revision = if exists(db, "leaderboard_seasonal_profile_changes")? {
        "(SELECT c.revision FROM main.leaderboard_seasonal_profile_changes c WHERE c.cycle_id=p.cycle_id AND c.aid=p.aid)"
    } else {
        "0"
    };
    let prestige = if exists(db, "progression_snapshots")? {
        "(SELECT s.prestige FROM main.progression_snapshots s WHERE s.mode='seasonal' AND s.cycle_id=p.cycle_id
          AND s.aid=p.aid AND s.prestige IS NOT NULL AND s.prestige>=0 ORDER BY s.profile_updated_at DESC,s.id DESC LIMIT 1)"
    } else {
        "NULL"
    };
    let only_aid = if by_aid { "AND p.aid=?2" } else { "" };
    db.prepare(&format!("SELECT p.aid,p.nickname,p.profile_updated_at,{kills} exact_kills,p.pmc_deaths,p.pmc_raids,
        p.lifetime_pvp_hours hours,{activity} activity_at,{v} pvp_stats_version,{parsed} parser_version,
        COALESCE({revision},0) source_revision,{prestige} prestige FROM main.player_profiles p
        WHERE p.mode='seasonal' AND p.cycle_id=?1 AND p.confirmed_banned=0
        AND NOT EXISTS (SELECT 1 FROM main.excluded_players e WHERE e.aid=p.aid)
        AND NOT EXISTS (SELECT 1 FROM players_db.excluded_players e WHERE e.aid=p.aid) {only_aid} ORDER BY p.aid"))
}
pub(super) fn each(
    db: &Connection,
    cycle: &str,
    aid: Option<i64>,
    mut emit: impl FnMut(Source) -> Result<(), Failure>,
) -> Result<(), Failure> {
    let mut rows_sql = prepare(db, aid.is_some())?;
    let mut rows = if let Some(aid) = aid {
        rows_sql.query(rusqlite::params![cycle, aid])?
    } else {
        rows_sql.query([cycle])?
    };
    while let Some(r) = rows.next()? {
        emit(candidate(r)?)?;
    }
    Ok(())
}
pub(super) fn each_change(
    db: &Connection,
    cycle: &str,
    after: i64,
    until: i64,
    mut emit: impl FnMut(i64, Option<Source>) -> Result<(), Failure>,
) -> Result<(), Failure> {
    use rusqlite::OptionalExtension;
    let mut changes = db.prepare(
        "SELECT aid FROM main.leaderboard_seasonal_profile_changes
        WHERE cycle_id=?1 AND change_id>?2 AND change_id<=?3 ORDER BY change_id",
    )?;
    let mut ids = changes.query(rusqlite::params![cycle, after, until])?;
    let mut lookup = prepare(db, true)?;
    while let Some(record) = ids.next()? {
        let aid = record.get::<_, i64>(0)?;
        emit(
            aid,
            lookup
                .query_row(rusqlite::params![cycle, aid], candidate)
                .optional()?,
        )?;
    }
    Ok(())
}
pub(crate) fn run() -> i32 {
    let mut args = std::env::args_os().skip(2);
    let cycle = args.next().and_then(|v| {
        let raw = v.to_str()?;
        crate::config::cycle(raw).filter(|id| id == raw)
    });
    let progression = args.next();
    let players = args.next();
    let raw = args.next();
    let aid = raw
        .as_ref()
        .and_then(|v| v.to_str())
        .and_then(|v| v.parse::<i64>().ok())
        .filter(|id| (1..=9_007_199_254_740_991).contains(id));
    let (Some(cycle), Some(progression), Some(players), None) =
        (cycle, progression, players, args.next())
    else {
        eprintln!("read-leaderboard-seasonal-source CYCLE PROGRESSION_SQLITE PLAYERS_SQLITE [AID]");
        return 2;
    };
    if raw.is_some() && aid.is_none() {
        eprintln!("invalid Seasonal leaderboard account");
        return 2;
    }
    let result = (|| -> Result<(), Failure> {
        let db = connect(Path::new(&progression), Path::new(&players))?;
        let mut output = io::BufWriter::new(io::stdout().lock());
        each(&db, &cycle, aid, |row| {
            serde_json::to_writer(&mut output, &row)?;
            output.write_all(b"\n")?;
            Ok(())
        })?;
        output.flush()?;
        Ok(())
    })();
    match result {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("Seasonal leaderboard source unavailable: {e}");
            1
        }
    }
}
