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

pub(super) fn find(
    db: &Connection,
    mode: &str,
    period: &'static str,
    aid: i64,
) -> rusqlite::Result<Option<Source>> {
    let columns = |table: &str| {
        db.prepare(&format!("PRAGMA players_db.table_info({table})"))?
            .query_map([], |row| row.get::<_, String>(1))?
            .collect::<rusqlite::Result<Vec<_>>>()
    };
    let current = columns("arena_mode_stats")?;
    let history = if period == "before-pve" {
        columns("arena_mode_stats_history")?
    } else {
        vec![]
    };
    let has = |column: &str| current.iter().any(|c| c == column);
    let metric = Projection {
        alias: "m",
        archive: "m_h",
        period,
    };
    let overall = Projection {
        alias: "o",
        archive: "o_h",
        period,
    };
    let m = |col| metric.pick(col, &history);
    let o = |col| overall.pick(col, &history);
    let fallback = |col| if has(col) { o(col) } else { "NULL".into() };
    let current_arp = fallback("current_arp");
    let best = fallback("best_arp");
    let raw = o("raw_json");
    let activity = ["gameplay_activity_at", "last_played_at"]
        .into_iter()
        .find(|c| has(c))
        .map_or("NULL".into(), m);
    let joins = if history.is_empty() {
        String::new()
    } else {
        format!("{} {}", metric.history_join(), overall.history_join())
    };
    let query=format!(
        "SELECT m.aid,COALESCE(p.nickname,'Unknown'),{},{},{},{activity},{},{},{},{},{current_arp},{best},
                CASE WHEN typeof({best}) IN ('integer','real') AND {best}>=0 AND {best}<=1.7976931348623157e308
                  THEN NULL WHEN length(CAST({raw} AS BLOB)) <= {MAX_RAW} THEN {raw} ELSE NULL END
         FROM players_db.arena_mode_stats m JOIN players_db.arena_mode_stats o ON o.aid=m.aid AND o.arena_mode='overall'
         {joins} LEFT JOIN players_db.mode_players p ON p.mode='arena' AND p.aid=m.aid
         WHERE m.aid=?1 AND m.arena_mode=?2 AND {} AND {}
           AND NOT EXISTS(SELECT 1 FROM players_db.excluded_players e WHERE e.aid=m.aid)",
        m("upstream_version"),m("parser_version"),m("fetched_at"),m("games_count"),m("kills"),m("deaths"),o("hours"),
        metric.eligible(&history),overall.eligible(&history),
    );
    db.query_row(
        &query,
        params![aid, mode, super::super::ARENA_PVE_SCAN_CUTOFF_MS],
        |row| {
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
        },
    )
    .optional()
}
