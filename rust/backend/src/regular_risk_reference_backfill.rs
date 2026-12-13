//! Fill legacy Regular risk columns from the exact saved snapshot, never upstream.
use crate::{
    leaderboard::publication_same_file, progression_timeline::stats_json, regular_risk::Counters,
};
use rusqlite::{Connection, OpenFlags, OptionalExtension, TransactionBehavior, params};
use serde_json::{Value, json};
use std::{path::Path, time::Duration};

const BATCH: i64 = 500;
const MAX_PAYLOAD: i64 = 12 * 1024 * 1024;
type Failure = Box<dyn std::error::Error>;

pub(crate) fn backfill(players: &Path, progression: &Path) -> Result<Value, Failure> {
    if !players.is_file() || !progression.is_file() || publication_same_file(players, progression)?
    {
        return Err(
            "risk backfill requires distinct existing players and progression SQLite files".into(),
        );
    }
    let opts = OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let mut db = Connection::open_with_flags(players, opts | OpenFlags::SQLITE_OPEN_READ_WRITE)?;
    let source = Connection::open_with_flags(progression, opts | OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    db.busy_timeout(Duration::from_secs(5))?;
    source.busy_timeout(Duration::from_secs(5))?;
    let players_ready=db.query_row("SELECT EXISTS(SELECT 1 FROM pragma_table_info('players') WHERE name='risk_parser_version')",[],|r|r.get::<_,bool>(0))?;
    let progression_ready=source.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='progression_snapshots' AND type='table')",
        [],|r|r.get::<_,bool>(0))?;
    if !players_ready || !progression_ready {
        return Ok(json!({"updated":0,"candidates":0}));
    }
    let mut latest=source.prepare_cached("SELECT CASE WHEN length(CAST(stats_json AS BLOB))<=?3 THEN stats_json ELSE NULL END
        FROM progression_snapshots WHERE mode='regular' AND cycle_id='persistent' AND aid=?1 AND upstream_updated_at=?2
        ORDER BY captured_at DESC,id DESC LIMIT 1")?;
    let mut after = 0_i64;
    let (mut candidates, mut updated) = (0usize, 0usize);
    loop {
        let batch = {
            let mut query=db.prepare_cached("SELECT aid,profile_updated_at FROM players p WHERE p.aid>?1
                AND risk_raids IS NULL AND COALESCE(risk_parser_version,0)<2 AND profile_updated_at>0
                AND NOT EXISTS(SELECT 1 FROM excluded_players e WHERE e.aid=p.aid) ORDER BY aid LIMIT ?2")?;
            query
                .query_map(params![after, BATCH], |r| {
                    Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?
        };
        let Some((last, _)) = batch.last() else {
            break;
        };
        after = *last;
        candidates += batch.len();
        let mut proposed = Vec::new();
        for (aid, version) in batch {
            let raw = latest
                .query_row(params![aid, version, MAX_PAYLOAD], |r| {
                    r.get::<_, Option<String>>(0)
                })
                .optional()?
                .flatten();
            let Some(stats) = raw
                .as_deref()
                .and_then(stats_json::decode)
                .map(Value::Object)
            else {
                continue;
            };
            if stats["profileUpdatedAt"].as_f64() != Some(version as f64) {
                continue;
            }
            let [raids, deaths, survived, kills, killed_pmc, streak, prestige] =
                Counters::stored_columns(&stats);
            if raids.is_none() {
                continue;
            }
            let parser = if stats["pvpStatsParserVersion"].is_null() {
                Some(0)
            } else {
                stats["pvpStatsParserVersion"].as_i64()
            };
            let Some(parser) = parser.filter(|n| (0..=9_007_199_254_740_991).contains(n)) else {
                continue;
            };
            proposed.push((
                aid, version, raids, deaths, survived, kills, killed_pmc, streak, prestige, parser,
            ));
        }
        if proposed.is_empty() {
            continue;
        }
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        {
            let mut update=tx.prepare_cached("UPDATE players SET risk_raids=?1,risk_deaths=?2,risk_survived=?3,risk_kills=?4,
                risk_killed_pmc=?5,risk_streak=?6,risk_prestige=?7,risk_parser_version=?8
                WHERE aid=?9 AND profile_updated_at=?10 AND risk_raids IS NULL AND COALESCE(risk_parser_version,0)<2
                  AND NOT EXISTS(SELECT 1 FROM excluded_players e WHERE e.aid=players.aid)")?;
            for (
                aid,
                version,
                raids,
                deaths,
                survived,
                kills,
                killed_pmc,
                streak,
                prestige,
                parser,
            ) in proposed
            {
                updated += update.execute(params![
                    raids, deaths, survived, kills, killed_pmc, streak, prestige, parser, aid,
                    version
                ])?;
            }
        }
        tx.commit()?;
    }
    Ok(json!({"updated":updated,"candidates":candidates}))
}
pub(crate) fn run() -> i32 {
    let mut args = std::env::args_os().skip(2);
    let (Some(players), Some(progression), None) = (args.next(), args.next(), args.next()) else {
        eprintln!(
            "backfill-regular-risk-references EXISTING_PLAYERS_SQLITE EXISTING_PROGRESSION_SQLITE"
        );
        return 2;
    };
    match backfill(Path::new(&players), Path::new(&progression)) {
        Ok(v) => {
            println!("{v}");
            0
        }
        Err(e) => {
            eprintln!("Regular risk backfill stopped: {e}");
            1
        }
    }
}
