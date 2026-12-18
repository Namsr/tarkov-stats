//! One explicit pass of due native average publications, preserving the Arena lease gate.
use crate::{average_refresh, config};
use rusqlite::{Connection, OpenFlags, OptionalExtension};
use serde_json::{Value, json};
use std::{path::Path, time::Duration};

const DEBOUNCE_MS: i64 = 5 * 60_000;
const MIN_INTERVAL_MS: i64 = 15 * 60_000;
const FORCE_INTERVAL_MS: i64 = 6 * 60 * 60_000;
const ACTIVE_ARENA_MS: i64 = 30 * 60_000;
type Failure = Box<dyn std::error::Error>;

#[derive(Default)]
struct State {
    generated: Option<i64>,
    dirty: Option<i64>,
    started: Option<i64>,
    completed: Option<i64>,
}
impl State {
    fn due(&self, now: i64) -> bool {
        let Some(generated) = self.generated.filter(|n| *n != 0) else {
            return self
                .started
                .is_none_or(|started| now.saturating_sub(started) >= MIN_INTERVAL_MS);
        };
        if now.saturating_sub(generated) >= FORCE_INTERVAL_MS {
            return true;
        }
        if self
            .dirty
            .is_none_or(|dirty| now.saturating_sub(dirty) < DEBOUNCE_MS)
        {
            return false;
        }
        self.completed
            .is_none_or(|done| now.saturating_sub(done) >= MIN_INTERVAL_MS)
    }
}
fn read(path: &Path) -> Result<Connection, Failure> {
    if !path.is_file() {
        return Err("average cycle requires explicit existing SQLite inputs".into());
    }
    let db = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    db.busy_timeout(Duration::from_secs(5))?;
    Ok(db)
}
fn table(db: &Connection, name: &str) -> rusqlite::Result<bool> {
    db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name=?1 AND type='table')",
        [name],
        |r| r.get(0),
    )
}
fn state(path: &Path, scope: &str) -> Result<State, Failure> {
    let db = read(path)?;
    if !table(&db, "average_publication_state")? {
        return Ok(State::default());
    }
    Ok(db.query_row(
        "SELECT c.generated_at,s.dirty_at,s.last_started_at,s.last_completed_at
        FROM (SELECT ?1 AS scope) AS w LEFT JOIN average_publication_state s USING(scope)
        LEFT JOIN average_publication_current c USING(scope)",
        [scope],
        |r| {
            Ok(State {
                generated: r.get(0)?,
                dirty: r.get(1)?,
                started: r.get(2)?,
                completed: r.get(3)?,
            })
        },
    )?)
}
fn arena_active(players: &Path, now: i64) -> Result<bool, Failure> {
    let db = read(players)?;
    if !table(&db, "arena_profile_sync_lease")? {
        return Ok(false);
    }
    let beat = db
        .query_row(
            "SELECT heartbeat_at FROM arena_profile_sync_lease WHERE id=1",
            [],
            |r| r.get::<_, Option<i64>>(0),
        )
        .optional()?
        .flatten();
    Ok(beat.is_some_and(|at| (0..ACTIVE_ARENA_MS).contains(&now.saturating_sub(at))))
}
fn run_job(
    players: &Path,
    progression: &Path,
    dest: &Path,
    worker: &Path,
    after_complete_night: bool,
) -> Result<(Value, i32), Failure> {
    if !players.is_file()
        || !dest.is_file()
        || crate::leaderboard::publication_same_file(players, dest)?
    {
        return Err(
            "average cycle requires distinct existing players and publication databases".into(),
        );
    }
    let conf = config::Config::from_env();
    if std::env::var("SEASONAL_ENABLED").as_deref() == Ok("true")
        && conf.leaderboard_cycle().is_none()
    {
        return Err("enabled Seasonal average scope has invalid cycle configuration".into());
    }
    let mut scopes = vec![
        ("regular".to_owned(), players),
        ("pve".to_owned(), players),
        ("arena".to_owned(), players),
    ];
    if let Some(cycle) = conf.leaderboard_cycle() {
        if !progression.is_file() || crate::leaderboard::publication_same_file(progression, dest)? {
            return Err("Seasonal average cycle requires distinct existing progression and publication databases".into());
        }
        scopes.push((format!("seasonal:{cycle}"), progression));
    }
    let mut outcomes = Vec::new();
    let mut failed = false;
    let mut deferred = false;
    for (scope, source) in scopes {
        let now = crate::now_ms();
        if arena_active(players, now)? {
            deferred = true;
            break;
        }
        if !after_complete_night && !state(dest, &scope)?.due(now) {
            outcomes.push(json!({"scope":scope,"status":"skipped"}));
            continue;
        }
        match average_refresh::run_job(
            scope.clone(),
            source,
            dest,
            worker,
            average_refresh::DEFAULT_BUDGET_MS,
        ) {
            Ok(publication) => {
                outcomes.push(json!({"scope":scope,"status":"published","publication":publication}))
            }
            Err(_) => {
                failed = true;
                outcomes.push(json!({"scope":scope,"status":"failed"}));
            }
        }
    }
    Ok((
        json!({"scopes":outcomes,"deferred":deferred}),
        if failed {
            1
        } else if deferred {
            75
        } else {
            0
        },
    ))
}
pub(crate) fn run() -> i32 {
    let mut args = std::env::args_os().skip(2);
    let (Some(players), Some(progression), Some(dest), Some(worker), mode) = (
        args.next(),
        args.next(),
        args.next(),
        args.next(),
        args.next(),
    ) else {
        eprintln!(
            "materialize-average-due PLAYERS_SQLITE PROGRESSION_SQLITE PUBLICATION_SQLITE RUST_WORKER"
        );
        return 2;
    };
    let after_complete_night = match mode.as_deref() {
        None => false,
        Some(v) if v == "--after-complete-night" && args.next().is_none() => true,
        _ => return 2,
    };
    match run_job(
        Path::new(&players),
        Path::new(&progression),
        Path::new(&dest),
        Path::new(&worker),
        after_complete_night,
    ) {
        Ok((v, status)) => {
            println!("{v}");
            status
        }
        Err(e) => {
            eprintln!("native average pass failed: {e}");
            1
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn native_publication_due_matches_staged_timing_edges() {
        let now = FORCE_INTERVAL_MS * 2;
        assert!(State::default().due(now));
        assert!(
            !State {
                started: Some(now - MIN_INTERVAL_MS + 1),
                ..Default::default()
            }
            .due(now)
        );
        assert!(
            State {
                started: Some(now - MIN_INTERVAL_MS),
                ..Default::default()
            }
            .due(now)
        );
        let state = State {
            generated: Some(now - FORCE_INTERVAL_MS + 1),
            ..Default::default()
        };
        assert!(!state.due(now));
        assert!(state.due(now + 1));
        assert!(
            !State {
                dirty: Some(now - DEBOUNCE_MS + 1),
                ..state
            }
            .due(now)
        );
        let state = State {
            dirty: Some(now - DEBOUNCE_MS),
            completed: Some(now - MIN_INTERVAL_MS + 1),
            ..state
        };
        assert!(!state.due(now));
        assert!(state.due(now + 1));
    }
}
