//! One explicit pass of due native display baselines and their Regular prerequisites.
use crate::{
    pve_achievement_baseline::{self as baseline, Mode},
    regular_risk_owner_publish, regular_risk_reference_backfill,
};
use rusqlite::{Connection, OpenFlags, OptionalExtension};
use serde_json::{Value, json};
use std::{path::Path, time::Duration};

const INTERVAL: i64 = 6 * 60 * 60_000;
const MAX_PAYLOAD: i64 = 1024 * 1024;
type Failure = Box<dyn std::error::Error>;

fn table(db: &Connection, name: &str) -> rusqlite::Result<bool> {
    db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name=?1 AND type='table')",
        [name],
        |r| r.get(0),
    )
}
fn status(players: &Path, mode: Mode, now: i64) -> Result<(bool, bool), Failure> {
    let db = Connection::open_with_flags(
        players,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    db.busy_timeout(Duration::from_secs(5))?;
    let owner_ready = mode != Mode::Regular
        || table(&db, "regular_risk_reference_state")?
            && db.query_row(
                "SELECT EXISTS(SELECT 1 FROM regular_risk_reference_state WHERE id=1)",
                [],
                |r| r.get::<_, bool>(0),
            )?;
    if !table(&db, "achievement_baseline_publications")? {
        return Ok((true, owner_ready));
    }
    let current = db
        .query_row(
            "SELECT generated_at,total,achievements_json FROM achievement_baseline_publications
        WHERE mode=?1 AND length(CAST(achievements_json AS BLOB))<=?2",
            rusqlite::params![mode.name(), MAX_PAYLOAD],
            |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, String>(2)?,
                ))
            },
        )
        .optional()?;
    let Some((at, total, payload)) = current else {
        return Ok((true, owner_ready));
    };
    let fresh = (0..INTERVAL).contains(&now.saturating_sub(at));
    let usable = fresh
        && serde_json::from_str::<Value>(&payload)
            .ok()
            .is_some_and(|body| {
                baseline::check(
                    json!({"mode":mode.name(),"total":total,"achievements":body}),
                    mode,
                )
                .is_ok()
            });
    Ok((!usable, owner_ready))
}
fn run_job(players: &Path, progression: &Path, worker: &Path) -> Result<(Value, i32), Failure> {
    if !players.is_file() {
        return Err("achievement cycle requires an existing players SQLite database".into());
    }
    let mut failed = false;
    let backfill = if progression.is_file() {
        match regular_risk_reference_backfill::backfill(players, progression) {
            Ok(v) => v,
            Err(e) => {
                failed = true;
                json!({"status":"failed","reason":baseline::failure_reason(e.as_ref())})
            }
        }
    } else {
        json!({"status":"not_available"})
    };
    let mut outcomes = Vec::new();
    for mode in [Mode::Regular, Mode::Pve] {
        let label = mode.name();
        let (due, owner_ready) = match status(players, mode, crate::now_ms()) {
            Ok(value) => value,
            Err(e) => {
                // Still abort before the next mode, just retain the failed step.
                outcomes.push(json!({"mode":label,"status":"failed","step":"status","reason":baseline::failure_reason(e.as_ref())}));
                return Ok((json!({"modes":outcomes,"regularRiskBackfill":backfill}), 1));
            }
        };
        if due {
            let result = if mode == Mode::Regular {
                baseline::publish_regular_with_retry(players, worker)
            } else {
                baseline::publish(players, worker, mode)
            };
            match result {
                Ok(v) => outcomes.push(json!({"mode":label,"status":"published","publication":v})),
                Err(e) => {
                    failed = true;
                    let mut row =
                        json!({"mode":label,"status":"failed","step":e.step,"reason":e.reason});
                    if mode == Mode::Regular {
                        row["attempts"] = json!(e.attempts);
                    }
                    outcomes.push(row);
                }
            }
        } else if !owner_ready {
            match regular_risk_owner_publish::publish(players) {
                Ok(v) => {
                    outcomes.push(json!({"mode":label,"status":"owners_rebuilt","publication":v}))
                }
                Err(e) => {
                    failed = true;
                    outcomes.push(json!({"mode":label,"status":"failed","step":"owners","reason":baseline::failure_reason(e.as_ref())}));
                }
            }
        } else {
            outcomes.push(json!({"mode":label,"status":"skipped"}));
        }
    }
    Ok((
        json!({"modes":outcomes,"regularRiskBackfill":backfill}),
        i32::from(failed),
    ))
}
pub(crate) fn run() -> i32 {
    let mut args = std::env::args_os().skip(2);
    let (Some(players), Some(progression), Some(worker), None) =
        (args.next(), args.next(), args.next(), args.next())
    else {
        eprintln!(
            "materialize-achievement-baselines-due PLAYERS_SQLITE PROGRESSION_SQLITE RUST_WORKER"
        );
        return 2;
    };
    match run_job(
        Path::new(&players),
        Path::new(&progression),
        Path::new(&worker),
    ) {
        Ok((v, status)) => {
            println!("{v}");
            status
        }
        Err(e) => {
            eprintln!("native achievement baseline pass failed: {e}");
            1
        }
    }
}
