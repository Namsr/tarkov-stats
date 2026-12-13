pub(super) mod arena_source;

use super::{MAX_SAFE_INTEGER, Scope};
use rusqlite::{Connection, OptionalExtension, Row, params, types::ValueRef};

#[derive(Debug)]
pub(super) struct Source {
    pub(super) aid: i64,
    pub(super) nickname: String,
    source_updated_at: f64,
    pub(super) parser_version: f64,
    pub(super) activity_at: Option<f64>,
    activity_source: Option<&'static str>,
    pub(super) matches: Option<f64>,
    pub(super) kills: Option<f64>,
    pub(super) deaths: Option<f64>,
    pub(super) hours: Option<f64>,
    pub(super) prestige: Option<i64>,
    pub(super) current_arp: Option<f64>,
    pub(super) best_arp: Option<f64>,
}
impl Source {
    pub(super) fn fingerprint(&self) -> String {
        let print = |v: Option<f64>| {
            v.map(|v| ryu_js::Buffer::new().format_finite(v).to_owned())
                .unwrap_or_default()
        };
        [
            self.nickname.clone(),
            print(Some(self.source_updated_at)),
            print(Some(self.parser_version)),
            print(self.activity_at),
            self.activity_source.unwrap_or("").into(),
            print(self.matches),
            print(self.kills),
            print(self.deaths),
            print(self.hours),
            print(self.current_arp),
            print(self.best_arp),
            self.prestige.map(|v| v.to_string()).unwrap_or_default(),
        ]
        .join("|")
    }
}

fn number(row: &Row<'_>, col: usize) -> rusqlite::Result<Option<f64>> {
    Ok(match row.get_ref(col)? {
        ValueRef::Null | ValueRef::Blob(_) => None,
        ValueRef::Integer(n) => Some(n as f64),
        ValueRef::Real(n) => Some(n),
        ValueRef::Text(s) => std::str::from_utf8(s).ok().and_then(crate::arena::number),
    }
    .filter(|n| n.is_finite()))
}
fn metric(row: &Row<'_>, col: usize) -> rusqlite::Result<Option<f64>> {
    Ok(number(row, col)?.filter(|v| *v >= 0.))
}
fn count(row: &Row<'_>, col: usize) -> rusqlite::Result<Option<f64>> {
    Ok(metric(row, col)?.filter(|v| *v <= MAX_SAFE_INTEGER && v.fract() == 0.))
}

fn read_nickname(row: &Row<'_>, blank_unknown: bool) -> rusqlite::Result<String> {
    let nickname = row.get_ref(1)?;
    let nickname = match nickname {
        ValueRef::Text(value) if !blank_unknown || !value.is_empty() => {
            String::from_utf8_lossy(value).into_owned()
        }
        ValueRef::Integer(n) if n != 0 => n.to_string(),
        ValueRef::Real(n) if n != 0. && n.is_finite() => {
            ryu_js::Buffer::new().format_finite(n).into()
        }
        _ => "Unknown".into(),
    };
    Ok(nickname)
}
fn point(row: &Row<'_>, seasonal: bool) -> rusqlite::Result<Source> {
    let v = number(row, 8)?.unwrap_or(0.);
    let known = v >= 1. && (seasonal || number(row, 9)? == Some(1.));
    let parser_version = if seasonal {
        number(row, 9)?.unwrap_or(0.)
    } else {
        v
    };
    let nickname = read_nickname(row, true)?;
    let activity_at = metric(row, 7)?;
    Ok(Source {
        aid: row.get(0)?,
        nickname,
        source_updated_at: number(row, 2)?.unwrap_or(0.),
        parser_version,
        kills: if known { count(row, 3)? } else { None },
        deaths: if known { count(row, 4)? } else { None },
        matches: if known { count(row, 5)? } else { None },
        hours: metric(row, 6)?,
        activity_at,
        activity_source: activity_at.map(|_| "skill"),
        prestige: count(row, 10)?.map(|v| v as i64),
        current_arp: None,
        best_arp: None,
    })
}

pub(super) fn find(db: &Connection, scope: &Scope, aid: i64) -> rusqlite::Result<Option<Source>> {
    if let (Some(mode), Some(period)) = (&scope.arena, scope.period) {
        return arena_source::find(db, mode, period, aid);
    }
    if scope.mode == "pvp-season" {
        return seasonal(
            db,
            scope
                .cycle
                .as_deref()
                .ok_or(rusqlite::Error::InvalidQuery)?,
            aid,
        );
    }
    let table = match scope.mode.as_str() {
        "regular" => "players",
        "pve" => "mode_players",
        _ => return Err(rusqlite::Error::InvalidQuery),
    };
    let columns = db
        .prepare(&format!("PRAGMA players_db.table_info({table})"))?
        .query_map([], |row| row.get::<_, String>(1))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let pick = |col: &'static str, pve: &'static str, other: &'static str| {
        if columns.iter().any(|c| c == col) {
            col
        } else if scope.mode == "pve" {
            pve
        } else {
            other
        }
    };
    let exact = pick(
        "pmc_killed_pmc",
        "json_extract(stats_json, '$.pmcKilledPmc')",
        "NULL",
    );
    let last = pick(
        "last_played_at",
        "json_extract(stats_json, '$.lastPlayedAt')",
        "NULL",
    );
    let v = pick(
        "pvp_stats_version",
        "COALESCE(json_extract(stats_json, '$.pvpStatsVersion'),0)",
        "0",
    );
    let prestige = pick("prestige", "NULL", "NULL");
    let local = if scope.mode == "pve" {
        "AND mode='pve'"
    } else {
        ""
    };
    db.query_row(&format!(
        "SELECT aid,nickname,profile_updated_at,{exact},pmc_deaths,pmc_raids,hours,{last},{v},pvp_stats_known,{prestige}
        FROM players_db.{table} WHERE aid=?1 {local}
          AND NOT EXISTS(SELECT 1 FROM players_db.excluded_players e WHERE e.aid={table}.aid)"),
        [aid], |row| point(row,false)).optional()
}

fn seasonal(db: &Connection, cycle: &str, aid: i64) -> rusqlite::Result<Option<Source>> {
    let columns = db
        .prepare("PRAGMA progression_db.table_info(player_profiles)")?
        .query_map([], |row| row.get::<_, String>(1))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let has = |col: &str| columns.iter().any(|c| c == col);
    let kills = if has("pmc_killed_pmc") {
        "p.pmc_killed_pmc"
    } else {
        "NULL"
    };
    let version = if has("pvp_stats_version") {
        "p.pvp_stats_version"
    } else {
        "0"
    };
    let parser = if has("pvp_stats_parser_version") {
        "p.pvp_stats_parser_version"
    } else {
        "0"
    };
    let activity = if has("leaderboard_activity_at") {
        "p.leaderboard_activity_at"
    } else {
        "NULL"
    };
    let snapshots: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM progression_db.sqlite_schema WHERE type='table' AND name='progression_snapshots')",
        [], |row| row.get(0))?;
    let prestige = if snapshots {
        "(SELECT s.prestige FROM progression_db.progression_snapshots s
          WHERE s.mode='seasonal' AND s.cycle_id=p.cycle_id AND s.aid=p.aid AND s.prestige>=0
          ORDER BY s.profile_updated_at DESC,s.id DESC LIMIT 1)"
    } else {
        "NULL"
    };
    db.query_row(&format!(
        "SELECT p.aid,p.nickname,p.profile_updated_at,{kills},p.pmc_deaths,p.pmc_raids,p.lifetime_pvp_hours,
          {activity},{version},{parser},{prestige}
         FROM progression_db.player_profiles p WHERE p.mode='seasonal' AND p.cycle_id=?1 AND p.aid=?2
           AND p.confirmed_banned=0
           AND NOT EXISTS(SELECT 1 FROM progression_db.excluded_players e WHERE e.aid=p.aid)
           AND NOT EXISTS(SELECT 1 FROM players_db.excluded_players e WHERE e.aid=p.aid)"),
        params![cycle,aid], |row| point(row,true)).optional()
}
