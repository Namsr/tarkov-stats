//! Native due pass for progression aggregates and population snapshots.
use crate::{
    config,
    progression_aggregates::{self, AggregatePublication},
    progression_pending,
    progression_timeline::population::{self, Publication},
    snapshot_normalization::Mode,
};
use rusqlite::{Connection, OpenFlags, OptionalExtension, params};
use serde_json::{Value, json};
use std::{path::Path, time::Duration};

const INTERVAL: i64 = 6 * 60 * 60_000;
const NORMALIZATION_MAX: usize = 100_000;
type Failure = Box<dyn std::error::Error>;

fn read(path: &Path) -> Result<Connection, Failure> {
    if !path.is_file() {
        return Err("progression due publication requires an existing SQLite database".into());
    }
    let db = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    db.busy_timeout(Duration::from_secs(5))?;
    Ok(db)
}
fn scope_config(db: &Connection) -> Result<Vec<(&'static str, String)>, Failure> {
    publication_scopes(db, crate::night_scope::offseason())
}

fn publication_scopes(
    db: &Connection,
    offseason: bool,
) -> Result<Vec<(&'static str, String)>, Failure> {
    let mut list = vec![
        ("regular", "persistent".into()),
        ("pve", "persistent".into()),
    ];
    if offseason {
        return Ok(list);
    }
    let mut query = db.prepare(
        "SELECT cycle_id FROM season_cycles WHERE mode='seasonal' AND enabled=1 ORDER BY cycle_id",
    )?;
    let saved = query.query_map([], |r| r.get::<_, String>(0))?;
    for cycle in saved {
        let cycle = cycle?;
        if config::cycle(&cycle).as_deref() != Some(cycle.as_str()) {
            return Err("invalid persisted Seasonal progression cycle".into());
        }
        list.push(("seasonal", cycle));
    }
    let conf = config::Config::from_env();
    if std::env::var("SEASONAL_ENABLED").as_deref() == Ok("true") {
        let current = conf
            .leaderboard_cycle()
            .ok_or("enabled Seasonal progression cycle has invalid configuration")?;
        if !list
            .iter()
            .any(|(mode, id)| *mode == "seasonal" && id == current)
        {
            return Err(
                "configured Seasonal cycle must first be enabled in the progression database"
                    .into(),
            );
        }
    }
    Ok(list)
}

#[test]
fn offseason_keeps_persisted_season_out_of_publications() {
    let db = Connection::open_in_memory().unwrap();
    db.execute_batch(
        "CREATE TABLE season_cycles(mode,cycle_id,enabled);
        INSERT INTO season_cycles VALUES('seasonal','kord-breach-s1',1);",
    )
    .unwrap();
    let scopes = publication_scopes(&db, true).unwrap();
    assert_eq!(
        scopes,
        vec![
            ("regular", "persistent".into()),
            ("pve", "persistent".into())
        ]
    );
    assert_eq!(db.total_changes(), 1);
}
fn due(db: &Connection, mode: &str, cycle: &str, now: i64) -> Result<bool, Failure> {
    let current = db
        .query_row(
            "SELECT c.generated_at,
        CASE WHEN json_valid(g.payload) THEN json_type(g.payload,'$.average') END
        FROM progression_population_current c JOIN progression_population_generations g
        ON c.mode=g.mode AND c.cycle_id=g.cycle_id AND c.generation=g.generation
        WHERE c.mode=?1 AND c.cycle_id=?2",
            params![mode, cycle],
            |r| Ok((r.get::<_, i64>(0)?, r.get::<_, Option<String>>(1)?)),
        )
        .optional()?;
    Ok(current.is_none_or(|(generated, kind)| {
        kind.as_deref() != Some("object") || !(0..INTERVAL).contains(&now.saturating_sub(generated))
    }))
}
fn run_job(path: &Path) -> Result<(Value, i32), Failure> {
    let db = read(path)?;
    let scopes = scope_config(&db)?;
    let label = path.to_str().ok_or("unsupported progression SQLite path")?;
    let now = crate::now_ms();
    let mut outcomes = Vec::new();
    let (mut failed, mut deferred) = (false, false);
    for (mode, cycle) in scopes {
        if !due(&db, mode, &cycle, now)? {
            outcomes.push(json!({"mode":mode,"cycleId":cycle,"status":"skipped"}));
            continue;
        }
        if mode == "regular" {
            match progression_pending::normalize_pending(path, Mode::Regular, NORMALIZATION_MAX) {
                Ok(result) if result["remaining"] == true => {
                    deferred = true;
                    outcomes.push(json!({"mode":mode,"cycleId":cycle,"status":"normalization_pending","normalization":result}));
                    continue;
                }
                Ok(_) => {}
                Err(_) => {
                    failed = true;
                    outcomes.push(json!({"mode":mode,"cycleId":cycle,"status":"failed","phase":"normalization"}));
                    continue;
                }
            }
        }
        match progression_aggregates::refresh_scope(path, mode, &cycle) {
            Ok(AggregatePublication::Published(_)) => {}
            Ok(AggregatePublication::Superseded(_)) => {
                deferred = true;
                outcomes
                    .push(json!({"mode":mode,"cycleId":cycle,"status":"aggregates_superseded"}));
                continue;
            }
            Err(_) => {
                failed = true;
                outcomes.push(
                    json!({"mode":mode,"cycleId":cycle,"status":"failed","phase":"aggregates"}),
                );
                continue;
            }
        }
        let result = population::run_with_receipt(&[
            label.into(),
            mode.into(),
            cycle.clone(),
            now.to_string(),
        ]);
        match result {
            Ok(Publication::Published(v)) => {
                outcomes.push(
                    json!({"mode":mode,"cycleId":cycle,"status":"published","publication":v}),
                );
            }
            Ok(Publication::Superseded(v)) => {
                deferred = true;
                outcomes.push(json!({
                    "mode": mode, "cycleId": cycle, "status": "population_superseded", "current": v,
                }));
            }
            Err(_) => {
                failed = true;
                outcomes.push(
                    json!({"mode":mode,"cycleId":cycle,"status":"failed","phase":"publication"}),
                );
            }
        }
    }
    Ok((
        json!({"scopes":outcomes}),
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
    let (Some(path), None) = (args.next(), args.next()) else {
        eprintln!("materialize-progression-due EXISTING_PROGRESSION_SQLITE");
        return 2;
    };
    match run_job(Path::new(&path)) {
        Ok((v, status)) => {
            println!("{v}");
            status
        }
        Err(e) => {
            eprintln!("native progression due pass failed: {e}");
            1
        }
    }
}
