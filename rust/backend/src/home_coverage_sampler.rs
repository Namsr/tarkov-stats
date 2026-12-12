use rusqlite::{Connection, OpenFlags, TransactionBehavior, params};
use serde::Serialize;
use std::{env, error::Error, time::Duration};

const DAY: i64 = 86_400_000;
const MOSCOW: i64 = 3 * 60 * 60 * 1000;
const SAMPLE: Duration = Duration::from_secs(60);
const SCHEMA: &str = "
 CREATE TABLE IF NOT EXISTS home_coverage_daily (
   day_start INTEGER PRIMARY KEY, total INTEGER NOT NULL, observed_at INTEGER NOT NULL
 );
 CREATE TABLE IF NOT EXISTS home_coverage_counter_state (
   id INTEGER PRIMARY KEY CHECK(id=1), seeded_at INTEGER NOT NULL, baseline INTEGER NOT NULL,
   from_count INTEGER NOT NULL, to_count INTEGER NOT NULL, starts_at INTEGER NOT NULL, ends_at INTEGER NOT NULL
 );";
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Window {
    from: i64,
    to: i64,
    starts_at: i64,
    ends_at: i64,
}

fn day(at: i64) -> i64 {
    (at + MOSCOW).div_euclid(DAY) * DAY - MOSCOW
}

fn sample(now: i64) -> Result<Window, Box<dyn Error + Send + Sync>> {
    if !(1..=9_007_199_254_740_991).contains(&now) {
        return Err("invalid observation time".into());
    }
    // Observe the same committed index metadata as the public reader; don't
    // hold either read handle while obtaining the writer's transaction.
    let (path, total) =
        crate::home_coverage::observed_count().ok_or("profile coverage unavailable")?;
    let mut db = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    db.busy_timeout(Duration::from_secs(1))?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    tx.execute_batch(SCHEMA)?;
    let latest: Option<i64> = tx.query_row(
        "SELECT MAX(observed_at) FROM home_coverage_daily",
        [],
        |row| row.get(0),
    )?;
    if latest.is_some_and(|at| at > now) {
        return Err("observation clock moved backwards".into());
    }
    let start = day(now);
    let end = start + DAY;
    tx.execute(
        "INSERT INTO home_coverage_daily VALUES(?1,?2,?3)
        ON CONFLICT(day_start) DO UPDATE SET total=excluded.total,observed_at=excluded.observed_at",
        params![start, total, now],
    )?;
    tx.execute(
        "INSERT OR IGNORE INTO home_coverage_counter_state VALUES(1,?1,?2,?2,?2,?3,?4)",
        params![now, total, start, end],
    )?;
    let (seeded,mut window)=tx.query_row(
        "SELECT seeded_at,from_count,to_count,starts_at,ends_at FROM home_coverage_counter_state WHERE id=1",
        [],|row|Ok((row.get::<_,i64>(0)?,Window {
            from:row.get(1)?,to:row.get(2)?,starts_at:row.get(3)?,ends_at:row.get(4)?,
        })))?;
    if !(1..=9_007_199_254_740_991).contains(&seeded) {
        return Err("invalid persisted observation time".into());
    }
    // A flat window from an older sampler can wait for a late index swap.
    // The first day's baseline and an already-published moving target stay fixed.
    if (window.starts_at < start || (day(seeded) != start && window.from == window.to))
        && total != window.to
    {
        window = Window {
            from: window.to,
            to: total,
            starts_at: now,
            ends_at: end,
        };
        tx.execute("UPDATE home_coverage_counter_state SET from_count=?1,to_count=?2,starts_at=?3,ends_at=?4 WHERE id=1",
            params![window.from,window.to,window.starts_at,window.ends_at])?;
    }
    tx.commit()?;
    Ok(window)
}
fn cli() -> Option<(bool, Option<i64>)> {
    let mut args = env::args().skip(2);
    match args.next().as_deref() {
        None => Some((false, None)),
        Some("--once") => match args.next().as_deref() {
            None => Some((true, None)),
            Some("--at-ms") => {
                let at = args.next()?.parse().ok()?;
                args.next().is_none().then_some((true, Some(at)))
            }
            _ => None,
        },
        _ => None,
    }
}
async fn repeating() {
    let shutdown = crate::shutdown_signal();
    tokio::pin!(shutdown);
    let mut tick = tokio::time::interval(SAMPLE);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        tokio::select! {
            _=&mut shutdown => return,
            _=tick.tick() => {
                let worker=tokio::task::spawn_blocking(|| sample(crate::now_ms()));
                match worker.await {
                    Ok(Ok(_))=>(),
                    Ok(Err(error))=>eprintln!("home coverage sampler: {error}"),
                    Err(error)=>eprintln!("home coverage sampler: {error}"),
                }
            }
        }
    }
}
pub(crate) fn run() -> i32 {
    let Some((once, at)) = cli() else {
        eprintln!("usage: tarkov-backend sample-home-coverage [--once [--at-ms <millis>]]");
        return 2;
    };
    if once {
        return match sample(at.unwrap_or_else(crate::now_ms)) {
            Ok(window) => {
                println!(
                    "{}",
                    serde_json::to_string(&window).expect("integer window")
                );
                0
            }
            Err(error) => {
                eprintln!("home coverage sampler: {error}");
                1
            }
        };
    }
    match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => {
            runtime.block_on(repeating());
            0
        }
        Err(error) => {
            eprintln!("home coverage sampler: {error}");
            1
        }
    }
}
