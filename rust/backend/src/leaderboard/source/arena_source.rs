use super::{Source, count, number, read_nickname};
use crate::{arena, progression_timeline::stats_json};
use flate2::bufread::GzDecoder;
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::io::Read;

const MAX_GROUP: usize = 1024 * 1024;
const MAX_ROWS: usize = 64;
const REF: &str = "__tarkovstats_arena_history";
const MAX_RAW: usize = 12 * MAX_GROUP;

fn hex(s: &str, len: usize) -> bool {
    s.len() == len
        && s.bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
}

fn decode_reference(db: &Connection, raw: String) -> Option<String> {
    let v: Value = match serde_json::from_str(&raw) {
        Ok(v) => v,
        Err(_) => return None,
    };
    let Some(parts) = v[REF].as_array() else {
        return Some(raw);
    };
    if v.as_object()?.len() != 1 || parts.len() != 4 || parts[0].as_f64() != Some(1.) {
        return None;
    }
    let sha = parts[1].as_str().filter(|s| hex(s, 64))?;
    let index = parts[2]
        .as_f64()
        .filter(|i| (0. ..MAX_ROWS as f64).contains(i) && i.fract() == 0.)?
        as usize;
    let checksum = parts[3].as_str().filter(|s| hex(s, 16))?;
    let expected = format!("{:x}", Sha256::digest(format!("{sha}:{index}")));
    if &expected[..16] != checksum {
        return None;
    }
    let (rows, expected_bytes, payload): (i64, i64, Vec<u8>) = db
        .query_row(
            "SELECT row_count,plain_bytes,payload FROM players_db.arena_history_payload_chunks
         WHERE sha256=?1 AND row_count BETWEEN 1 AND ?2 AND plain_bytes BETWEEN 2 AND ?3
           AND length(payload)<=?4",
            params![
                sha,
                MAX_ROWS as i64,
                MAX_GROUP as i64,
                (MAX_GROUP + 1024) as i64
            ],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .ok()?;
    let mut remaining = payload.as_slice();
    let mut decoded = Vec::new();
    loop {
        let mut reader = GzDecoder::new(remaining);
        reader
            .by_ref()
            .take((MAX_GROUP + 1 - decoded.len()) as u64)
            .read_to_end(&mut decoded)
            .ok()?;
        if decoded.len() > MAX_GROUP {
            return None;
        }
        remaining = reader.into_inner();
        if remaining.is_empty() || remaining[0] == 0 {
            break;
        }
    }
    if decoded.len() as i64 != expected_bytes || format!("{:x}", Sha256::digest(&decoded)) != sha {
        return None;
    }
    let strings: Vec<String> = serde_json::from_slice(&decoded).ok()?;
    if strings.len() as i64 != rows || index >= strings.len() {
        return None;
    }
    strings.into_iter().nth(index)
}
fn best_arp(db: &Connection, raw: String) -> Option<f64> {
    let raw = decode_reference(db, raw)?;
    let value = stats_json::decode(&raw)?;
    let counters = value.get("sourceCounters")?;
    let counters = counters
        .get("Counters")
        .filter(|v| !v.is_null())
        .unwrap_or(counters);
    let v = if let Some(items) = counters["Items"].as_array() {
        &items.iter().find(|row| {
            row["Key"]
                .as_array()
                .is_some_and(|key| key.len() == 1 && key[0] == "BestArp")
        })?["Value"]
    } else {
        &counters["BestArp"]
    };
    v.as_f64()
        .or_else(|| v.as_str().and_then(arena::number))
        .or_else(|| v.as_bool().map(|b| if b { 1. } else { 0. }))
        .filter(|n| n.is_finite() && *n >= 0.)
}

struct Projection {
    alias: &'static str,
    archive: &'static str,
    period: &'static str,
}
impl Projection {
    fn history_join(&self) -> String {
        format!(
            "LEFT JOIN players_db.arena_mode_stats_history {} ON {}.rowid=(
             SELECT h.rowid FROM players_db.arena_mode_stats_history h
              WHERE {}.fetched_at >= ?3 AND h.aid={}.aid AND h.arena_mode={}.arena_mode
                AND h.fetched_at < ?3 ORDER BY h.upstream_version DESC,h.parser_version DESC LIMIT 1)",
            self.archive,self.archive,self.alias,self.alias,self.alias,
        )
    }
    fn pick(&self, column: &str, history: &[String]) -> String {
        if history.is_empty() {
            return format!("{}.{column}", self.alias);
        }
        let older = if history.iter().any(|c| c == column) {
            format!("{}.{column}", self.archive)
        } else {
            "NULL".into()
        };
        format!(
            "CASE WHEN {}.fetched_at < ?3 THEN {}.{column} ELSE {older} END",
            self.alias, self.alias
        )
    }
    fn eligible(&self, history: &[String]) -> String {
        if self.period == "after-pve" {
            format!("{}.fetched_at >= ?3", self.alias)
        } else if history.is_empty() {
            format!("{}.fetched_at < ?3", self.alias)
        } else {
            format!(
                "({}.fetched_at < ?3 OR {}.rowid IS NOT NULL)",
                self.alias, self.archive
            )
        }
    }
}

fn columns(db: &Connection, table: &str) -> rusqlite::Result<Vec<String>> {
    db.prepare(&format!("PRAGMA players_db.table_info({table})"))?
        .query_map([], |row| row.get::<_, String>(1))?
        .collect()
}
struct Snapshots {
    current: Vec<String>,
    history: Vec<String>,
    metric: Projection,
    overall: Projection,
}
impl Snapshots {
    fn new(db: &Connection, period: &'static str) -> rusqlite::Result<Self> {
        Ok(Self {
            current: columns(db, "arena_mode_stats")?,
            history: if period == "before-pve" {
                columns(db, "arena_mode_stats_history")?
            } else {
                vec![]
            },
            metric: Projection {
                alias: "m",
                archive: "m_h",
                period,
            },
            overall: Projection {
                alias: "o",
                archive: "o_h",
                period,
            },
        })
    }
    fn join(&self) -> String {
        let join = if self.history.is_empty() {
            String::new()
        } else {
            format!(
                "{} {}",
                self.metric.history_join(),
                self.overall.history_join()
            )
        };
        format!(
            "FROM players_db.arena_mode_stats m JOIN players_db.arena_mode_stats o ON o.aid=m.aid AND o.arena_mode='overall' {join}"
        )
    }
    fn eligible(&self) -> String {
        format!(
            "{} AND {} AND NOT EXISTS(SELECT 1 FROM players_db.excluded_players e WHERE e.aid=m.aid)",
            self.metric.eligible(&self.history),
            self.overall.eligible(&self.history)
        )
    }
}
fn query(
    db: &Connection,
    period: &'static str,
    keyed: bool,
    publication: bool,
) -> rusqlite::Result<String> {
    let snapshots = Snapshots::new(db, period)?;
    let Snapshots {
        current,
        history,
        metric,
        overall,
    } = &snapshots;
    let has = |column: &str| current.iter().any(|c| c == column);
    let m = |col| metric.pick(col, history);
    let o = |col| overall.pick(col, history);
    let fallback = |col| if has(col) { o(col) } else { "NULL".into() };
    let current_arp = fallback("current_arp");
    let best = fallback("best_arp");
    let raw = o("raw_json");
    let activity = ["gameplay_activity_at", "last_played_at"]
        .into_iter()
        .find(|c| has(c))
        .map_or("NULL".into(), m);
    let from = snapshots.join();
    let eligible = snapshots.eligible();
    let limited = if keyed {
        "m.aid=?1 AND"
    } else {
        "?1 IS NULL AND"
    };
    let revisions = publication
        && db.query_row(
            "SELECT EXISTS(SELECT 1 FROM players_db.sqlite_schema
        WHERE type='table' AND name='leaderboard_profile_changes')",
            [],
            |r| r.get::<_, bool>(0),
        )?;
    let revision = if revisions {
        ",COALESCE((SELECT c.revision FROM players_db.leaderboard_profile_changes c WHERE c.mode='arena' AND c.aid=m.aid),0)"
    } else {
        ",0"
    };
    Ok(format!(
        "SELECT m.aid,COALESCE(p.nickname,'Unknown'),{},{},{},{activity},{},{},{},{},{current_arp},{best},
                CASE WHEN typeof({best}) IN ('integer','real') AND {best}>=0 AND {best}<=1.7976931348623157e308
                  THEN NULL WHEN length(CAST({raw} AS BLOB)) <= {MAX_RAW} THEN {raw} ELSE NULL END{revision}
         {from} LEFT JOIN players_db.mode_players p ON p.mode='arena' AND p.aid=m.aid
         WHERE {limited} m.arena_mode=?2 AND {eligible} ORDER BY m.aid",
        m("upstream_version"),m("parser_version"),m("fetched_at"),m("games_count"),m("kills"),m("deaths"),o("hours"),
    ))
}
fn read(db: &Connection, row: &rusqlite::Row<'_>) -> rusqlite::Result<Source> {
    let gameplay = super::metric(row, 5)?;
    let fetched = super::metric(row, 4)?;
    let best = super::metric(row, 11)?.or_else(|| {
        row.get::<_, Option<String>>(12)
            .ok()
            .flatten()
            .and_then(|raw| best_arp(db, raw))
    });
    Ok(Source {
        aid: row.get(0)?,
        nickname: read_nickname(row, false)?,
        source_updated_at: number(row, 2)?.unwrap_or(0.),
        parser_version: number(row, 3)?.unwrap_or(0.),
        activity_at: gameplay.or(fetched),
        activity_source: gameplay
            .map(|_| "gameplay_date")
            .or(fetched.map(|_| "profile_check")),
        matches: count(row, 6)?,
        kills: count(row, 7)?,
        deaths: count(row, 8)?,
        hours: super::metric(row, 9)?,
        current_arp: super::metric(row, 10)?,
        best_arp: best,
        prestige: None,
    })
}
pub(super) fn find(
    db: &Connection,
    mode: &str,
    period: &'static str,
    aid: i64,
) -> rusqlite::Result<Option<Source>> {
    let query = query(db, period, true, false)?;
    db.query_row(
        &query,
        params![aid, mode, super::super::ARENA_PVE_SCAN_CUTOFF_MS],
        |row| read(db, row),
    )
    .optional()
}

pub(in super::super) const MODES: [&str; 5] = [
    "blastGang",
    "checkpoint",
    "lastHero",
    "shootOutDuo",
    "teamFight",
];
pub(in super::super) type Failure = Box<dyn std::error::Error>;

pub(in super::super) fn open(players: &std::path::Path) -> Result<Connection, Failure> {
    if !players.is_file() {
        return Err("Arena leaderboard requires an existing players SQLite database".into());
    }
    use rusqlite::OpenFlags;
    let db = Connection::open_in_memory_with_flags(
        OpenFlags::SQLITE_OPEN_READ_WRITE
            | OpenFlags::SQLITE_OPEN_CREATE
            | OpenFlags::SQLITE_OPEN_URI
            | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    db.busy_timeout(std::time::Duration::from_secs(5))?;
    let mut uri = url::Url::from_file_path(std::path::absolute(players)?)
        .map_err(|_| "invalid players database path")?;
    uri.query_pairs_mut().append_pair("mode", "ro");
    db.execute("ATTACH DATABASE ?1 AS players_db", [uri.as_str()])?;
    db.pragma_update(None, "query_only", true)?;
    Ok(db)
}
fn whole(n: f64) -> rusqlite::Result<i64> {
    if n.fract() != 0.0 || !(0.0..=9_007_199_254_740_991.0).contains(&n) {
        return Err(rusqlite::Error::InvalidQuery);
    }
    Ok(n as i64)
}
pub(in super::super) fn each(
    db: &Connection,
    mode: &str,
    period: &'static str,
    cutoff: i64,
    aid: Option<i64>,
    mut visit: impl FnMut(super::super::candidate::Source) -> Result<(), Failure>,
) -> Result<(), Failure> {
    let sql = query(db, period, aid.is_some(), true)?;
    let mut stmt = db.prepare(&sql)?;
    let mut rows = stmt.query(params![aid, mode, cutoff])?;
    while let Some(row) = rows.next()? {
        visit(to_candidate(db, row)?)?;
    }
    Ok(())
}
fn to_candidate(
    db: &Connection,
    row: &rusqlite::Row<'_>,
) -> rusqlite::Result<super::super::candidate::Source> {
    let value = read(db, row)?;
    Ok(super::super::candidate::Source {
        aid: value.aid,
        nickname: value.nickname,
        source_updated_at: whole(value.source_updated_at)?,
        source_revision: Some(row.get(13)?),
        parser_version: whole(value.parser_version)?,
        activity_at: value.activity_at.map(whole).transpose()?,
        activity_source: value.activity_source.map(str::to_owned),
        matches: value.matches,
        kills: value.kills,
        deaths: value.deaths,
        hours: value.hours,
        current_arp: value.current_arp,
        best_arp: value.best_arp,
        prestige: None,
    })
}
pub(in super::super) fn changed(
    db: &Connection,
    mode: &str,
    period: &'static str,
    cutoff: i64,
    window: (i64, i64),
    mut visit: impl FnMut(i64, Option<super::super::candidate::Source>) -> Result<(), Failure>,
) -> Result<(), Failure> {
    let sql = query(db, period, true, true)?;
    let mut lookup = db.prepare(&sql)?;
    let mut statement = db.prepare(
        "SELECT aid FROM players_db.leaderboard_profile_changes
        WHERE mode='arena' AND change_id>?1 AND change_id<=?2 ORDER BY change_id",
    )?;
    let mut ids = statement.query(params![window.0, window.1])?;
    while let Some(record) = ids.next()? {
        let aid = record.get::<_, i64>(0)?;
        visit(
            aid,
            lookup
                .query_row(params![aid, mode, cutoff], |row| to_candidate(db, row))
                .optional()?,
        )?;
    }
    Ok(())
}
pub(in super::super) fn tabs(
    db: &Connection,
    period: &'static str,
    cutoff: i64,
) -> Result<Value, Failure> {
    let snapshots = Snapshots::new(db, period)?;
    let games = snapshots.metric.pick("games_count", &snapshots.history);
    let from = snapshots.join();
    let eligible = snapshots.eligible();
    let mut stmt = db.prepare(&format!(
        "SELECT m.arena_mode,COUNT(*) {from} WHERE m.arena_mode<>'overall'
        AND {games} IS NOT NULL AND {eligible} GROUP BY m.arena_mode"
    ))?;
    let counts = stmt
        .query_map(
            params![rusqlite::types::Null, rusqlite::types::Null, cutoff],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)),
        )?
        .collect::<rusqlite::Result<std::collections::BTreeMap<_, _>>>()?;
    let mut tabs = MODES.map(|name| (name, counts.get(name).copied().unwrap_or(0)));
    tabs.sort_by_key(|(name, count)| (*name != "blastGang", -*count, *name));
    Ok(Value::Array(
        tabs.into_iter()
            .map(|(mode, count)| serde_json::json!({"mode":mode,"knownMatchProfiles":count}))
            .collect(),
    ))
}
