//! Run the four native collector entry points in bounded rounds.
use rusqlite::{Connection, OpenFlags};
use serde_json::{Value, json};
use std::{env, io, path::Path, process::Stdio, time::Duration};
use tokio::{
    io::{AsyncReadExt, BufReader},
    process::{Child, Command},
    sync::watch,
    time::{self, Instant},
};

const MAX_RUNTIME: u64 = 5 * 60 * 60_000;
const MAX_STALLED_SINGLE: u32 = 3;
const ROUND_SLICE: u64 = 5 * 60_000;
const CLOSE_MS: u64 = 5_000;
const MAX_SUMMARY: u64 = 128 * 1024;
type Failure = Box<dyn std::error::Error>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    Arena,
    Regular,
    Pve,
    Seasonal,
}
impl Mode {
    fn spec(self) -> (&'static str, &'static str, &'static str) {
        match self {
            Self::Arena => (
                "arena",
                "sync-arena-profiles",
                "ARENA_PROFILE_SYNC_MAX_RUN_MS",
            ),
            Self::Regular => (
                "regular",
                "sync-regular-profiles",
                "REGULAR_PROFILE_SYNC_MAX_RUN_MS",
            ),
            Self::Pve => ("pve", "sync-pve-profiles", "PVE_PROFILE_SYNC_MAX_RUN_MS"),
            Self::Seasonal => (
                "seasonal",
                "sync-seasonal-profiles",
                "SEASONAL_FEED_MAX_RUN_MS",
            ),
        }
    }
}

#[derive(Default)]
struct Outcome {
    code: Option<i32>,
    summary: Value,
    interrupted: bool,
}
impl Outcome {
    fn complete(&self) -> bool {
        !self.interrupted
            && self.code == Some(0)
            && matches!(self.summary["feedHttpStatus"].as_u64(), Some(200 | 304))
            && !self.summary["feedError"].is_string()
            && self.summary["errors"].as_u64() == Some(0)
            && self.summary["backlog"].as_u64() == Some(0)
    }
    fn failed(&self) -> bool {
        self.interrupted
            || self.code != Some(0)
            || !self.summary.is_object()
            || self.summary["feedError"].is_string()
            || self.summary["errors"].as_u64().unwrap_or(0) > 0
    }
}

fn release_arena(path: &Path, owner: &str) -> rusqlite::Result<()> {
    let db = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    db.busy_timeout(Duration::from_secs(1))?;
    let present: bool = db.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='arena_profile_sync_lease' AND type='table')", [], |row| row.get(0))?;
    if present {
        db.execute(
            "DELETE FROM arena_profile_sync_lease WHERE id=1 AND owner=?1",
            [owner],
        )?;
    }
    Ok(())
}

pub(crate) async fn stop_child(
    child: &mut Child,
    deadline: Instant,
) -> io::Result<std::process::ExitStatus> {
    #[cfg(unix)]
    if let Some(pid) = child.id().and_then(|id| i32::try_from(id).ok()) {
        // This is our own child and has not been reaped. It retains its PID
        // until wait returns, so this cannot signal a recycled process ID.
        unsafe {
            libc::kill(pid, libc::SIGTERM);
        }
        if let Ok(result) = time::timeout_at(deadline, child.wait()).await {
            return result;
        }
    }
    #[cfg(not(unix))]
    let _ = deadline;
    let _ = child.start_kill();
    child.wait().await
}

struct Cutoffs {
    work: Instant,
    hard: Instant,
    close: Instant,
}

async fn attempt(
    mode: Mode,
    bin: &Path,
    players: &Path,
    progression: &Path,
    cutoffs: Cutoffs,
    mut cancel: watch::Receiver<bool>,
) -> Result<Outcome, Failure> {
    let Cutoffs { work, hard, close } = cutoffs;
    let (_, command, setting) = mode.spec();
    let remaining = work.saturating_duration_since(Instant::now()).as_millis() as u64;
    let mut process = Command::new(bin);
    process.arg(command);
    match mode {
        Mode::Arena => {
            process.arg(players);
        }
        Mode::Seasonal => {
            process.arg(progression).arg(players);
        }
        _ => {
            process.arg(players).arg(progression);
        }
    }
    let arena_owner = if mode == Mode::Arena {
        Some(crate::pve_feed::token()?)
    } else {
        None
    };
    if let Some(owner) = &arena_owner {
        process
            .env("ARENA_PROFILE_SYNC_RUN_ID", owner)
            .env("ARENA_PROFILE_SYNC_RPS", "2")
            .env("ARENA_PROFILE_SYNC_CONCURRENCY", "2");
    }
    match mode {
        Mode::Regular => {
            process.env("REGULAR_PROFILE_SYNC_RPS", "1");
        }
        Mode::Pve => {
            process.env("PVE_PROFILE_SYNC_RPS", "1");
        }
        Mode::Seasonal => {
            process.env("SEASONAL_FEED_RPS", "1");
        }
        Mode::Arena => {}
    }
    process
        .env(setting, remaining.max(60_000).to_string())
        .env(
            "PROFILE_QUEUE_DEADLINE_MS",
            crate::now_ms().saturating_add(remaining as i64).to_string(),
        )
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .kill_on_drop(true);
    let mut child = process.spawn()?;
    let stdout = child.stdout.take().ok_or("collector stdout missing")?;
    let reader = tokio::spawn(async move {
        let mut bytes = Vec::new();
        BufReader::new(stdout)
            .take(MAX_SUMMARY + 1)
            .read_to_end(&mut bytes)
            .await?;
        Ok::<_, io::Error>(bytes)
    });
    let (status, interrupted) = tokio::select! {
        biased;
        _=cancel.wait_for(|signal| *signal)=>(stop_child(&mut child,close.min(Instant::now()+Duration::from_millis(CLOSE_MS))).await,true),
        _=time::sleep_until(hard)=>(stop_child(&mut child,close.min(Instant::now()+Duration::from_millis(CLOSE_MS))).await,true),
        result=child.wait()=>(result,false),
    };
    if status.is_ok()
        && let Some(owner) = arena_owner
        && tokio::task::block_in_place(|| release_arena(players, &owner)).is_err()
    {
        eprintln!("Arena collector's exact lease could not be retired");
    }
    let code = status?.code();
    let mut reader = reader;
    let summary = match time::timeout_at(close, &mut reader).await {
        Ok(Ok(Ok(bytes))) if bytes.len() as u64 <= MAX_SUMMARY => {
            serde_json::from_slice(&bytes).unwrap_or(Value::Null)
        }
        _ => {
            reader.abort();
            Value::Null
        }
    };
    Ok(Outcome {
        code,
        summary,
        interrupted,
    })
}

// A single repeatedly failing public object must not retain all three job locks for five hours.
// A blocked mode is explicitly INCOMPLETE; the row remains retryable on the next Night.
fn stalled_single(o: &Outcome) -> bool {
    let s = &o.summary;
    !o.interrupted
        && o.code == Some(0)
        && matches!(s["feedHttpStatus"].as_u64(), Some(200 | 304))
        && !s["feedError"].is_string()
        && s["stopped"] == false
        && ["backlog", "attempted", "deferred", "errors"]
            .iter()
            .all(|k| s[*k].as_u64() == Some(1))
        && ["completed", "notFound", "queuedVersions"]
            .iter()
            .all(|k| s[*k].as_u64() == Some(0))
}

struct State {
    mode: Mode,
    complete: bool,
    failures: u32,
    stalled: u32,
    result: Outcome,
    next: Instant,
}
fn after_outcome(state: &mut State, now: Instant, outcome: Outcome) {
    state.complete = outcome.complete();
    state.stalled = if stalled_single(&outcome) {
        state.stalled.saturating_add(1)
    } else {
        0
    };
    if state.stalled == MAX_STALLED_SINGLE {
        crate::log_json(
            &json!({"event":"profile_drain_stalled_tail","mode":state.mode.spec().0,"consecutiveRounds":state.stalled,"backlog":1,"retry":"next_invocation"}),
        );
    }
    state.failures = if outcome.failed() {
        state.failures.saturating_add(1)
    } else {
        0
    };
    let backoff = if state.failures == 0 {
        0
    } else {
        (60_000_u64 << state.failures.min(3)).min(300_000)
    };
    let idle = if !state.complete && outcome.summary["attempted"].as_u64().unwrap_or(0) == 0 {
        60_000
    } else {
        0
    };
    state.next = now + Duration::from_millis(backoff.max(idle));
    state.result = outcome;
}

fn collector_modes(offseason: bool) -> &'static [Mode] {
    if offseason {
        &[Mode::Arena, Mode::Regular, Mode::Pve]
    } else {
        &[Mode::Arena, Mode::Regular, Mode::Pve, Mode::Seasonal]
    }
}

#[test]
fn offseason_collectors_are_explicit() {
    assert_eq!(
        collector_modes(true),
        &[Mode::Arena, Mode::Regular, Mode::Pve]
    );
    assert_eq!(collector_modes(false).last(), Some(&Mode::Seasonal));
}

async fn drain(
    bin: &Path,
    players: &Path,
    progression: &Path,
    budget: u64,
    mut cancel: watch::Receiver<bool>,
) -> Value {
    let start = Instant::now();
    let close = start + Duration::from_millis(budget);
    let end = start + Duration::from_millis(budget.saturating_sub(CLOSE_MS));
    let mut states: Vec<_> = collector_modes(crate::night_scope::offseason())
        .iter()
        .map(|&mode| State {
            mode,
            complete: false,
            failures: 0,
            stalled: 0,
            result: Outcome::default(),
            next: start,
        })
        .collect();
    let mut rounds = 0;
    while !*cancel.borrow()
        && Instant::now() < end
        && states
            .iter()
            .any(|s| !s.complete && s.stalled < MAX_STALLED_SINGLE)
    {
        let mut visited = false;
        for state in &mut states {
            let now = Instant::now();
            if *cancel.borrow() || now >= end {
                break;
            }
            if state.complete || state.stalled >= MAX_STALLED_SINGLE || state.next > now {
                continue;
            }
            if !visited {
                rounds += 1;
                visited = true;
            }
            let hard = end.min(now + Duration::from_millis(ROUND_SLICE));
            let work = hard
                - Duration::from_millis(
                    30_000.min(hard.duration_since(now).as_millis() as u64 / 5),
                );
            crate::log_json(
                &json!({"event":"profile_drain_mode_start","mode":state.mode.spec().0,"round":rounds}),
            );
            let outcome = match attempt(
                state.mode,
                bin,
                players,
                progression,
                Cutoffs { work, hard, close },
                cancel.clone(),
            )
            .await
            {
                Ok(outcome) => outcome,
                Err(_) => {
                    crate::log_json(
                        &json!({"event":"profile_drain_collector_failed","mode":state.mode.spec().0}),
                    );
                    Outcome::default()
                }
            };
            after_outcome(state, Instant::now(), outcome);
        }
        if !visited && !*cancel.borrow() {
            let next = states
                .iter()
                .filter(|s| !s.complete && s.stalled < MAX_STALLED_SINGLE)
                .map(|s| s.next)
                .min()
                .unwrap_or(end)
                .min(end);
            tokio::select! { biased; _=cancel.wait_for(|signal|*signal)=>{}, _=time::sleep_until(next)=>{} }
        }
    }
    let stopped = *cancel.borrow();
    let complete = !stopped && states.iter().all(|s| s.complete);
    let modes=states.iter().map(|state|{
        let summary=&state.result.summary;
        (state.mode.spec().0.into(),json!({"complete":state.complete,"code":state.result.code,"stalledSingleRounds":state.stalled,
            "feedHttpStatus":summary["feedHttpStatus"],"backlog":summary["backlog"],"deferred":summary["deferred"],
            "errors":summary["errors"],"stopReason":summary["stopReason"],"interrupted":state.result.interrupted,
            "cycleId":summary["cycleId"],"summaryAt":summary["at"],
            "lastAttempted":summary["attempted"],"lastCompleted":summary["completed"]}))
    }).collect::<serde_json::Map<String,Value>>();
    json!({"event":"native_profile_drain_summary","collectorsComplete":complete,
        "reason":if stopped{"signal"}else if complete{"collectors_complete"}else if states.iter().all(|s|s.complete || s.stalled>=MAX_STALLED_SINGLE){"stalled_single_profile"}else{"deadline"},
        "rounds":rounds,"modes":modes,"legacyParserRefresh":"not_run"})
}

pub(crate) fn run() -> i32 {
    let args: Vec<_> = env::args_os().skip(2).collect();
    let [players, progression] = args.as_slice() else {
        eprintln!(
            "usage: tarkov-backend drain-profile-queues EXISTING_PLAYERS EXISTING_PROGRESSION"
        );
        return 2;
    };
    let players = Path::new(players);
    let progression = Path::new(progression);
    if !players.is_file() || !progression.is_file() {
        eprintln!("profile drain requires both existing databases");
        return 2;
    }
    let budget = match env::var("PROFILE_QUEUE_DEADLINE_MS")
        .ok()
        .filter(|value| !value.is_empty())
    {
        Some(value) => match value.parse::<i64>() {
            Ok(at) if (1..=9_007_199_254_740_991).contains(&at) => {
                MAX_RUNTIME.min(at.saturating_sub(crate::now_ms()).max(0) as u64)
            }
            _ => {
                eprintln!("invalid PROFILE_QUEUE_DEADLINE_MS");
                return 2;
            }
        },
        None => MAX_RUNTIME,
    };
    let result = (|| -> Result<Value, Failure> {
        let bin = env::current_exe()?;
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()?;
        Ok(rt.block_on(async {
            let (send, recv) = watch::channel(false);
            let stop = tokio::spawn(async move {
                crate::shutdown_signal().await;
                let _ = send.send(true);
                // Keep the receiver's wildcard wait pending until it sees true.
                std::future::pending::<()>().await;
            });
            let result = drain(&bin, players, progression, budget, recv).await;
            stop.abort();
            result
        }))
    })();
    match result {
        Ok(report) => {
            crate::log_json(&report);
            if report["collectorsComplete"] == true {
                0
            } else if report["reason"] == "signal" {
                143
            } else {
                75
            }
        }
        Err(error) => {
            eprintln!("profile drain failed: {error}");
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn repeated_tail_is_bounded_and_never_reported_complete() {
        let start = Instant::now();
        let reply = || Outcome {
            code: Some(0),
            summary: json!({"feedHttpStatus":304,"stopped":false,"errors":1,"deferred":1,"backlog":1,"attempted":1,"completed":0,"notFound":0,"queuedVersions":0}),
            interrupted: false,
        };
        let mut state = State {
            mode: Mode::Regular,
            complete: false,
            failures: 0,
            stalled: 0,
            result: Outcome::default(),
            next: start,
        };
        for n in 1..=MAX_STALLED_SINGLE {
            after_outcome(&mut state, start, reply());
            assert_eq!(state.stalled, n);
            assert!(!state.complete);
        }
        let mut changed = reply();
        changed.summary["completed"] = json!(1);
        after_outcome(&mut state, start, changed);
        assert_eq!(state.stalled, 0);
        let mut partial = reply();
        partial.summary["stopped"] = json!(true);
        assert!(!stalled_single(&partial));
        let mut broken = reply();
        broken.summary["feedHttpStatus"] = json!(503);
        assert!(!stalled_single(&broken));
        let mut empty = reply();
        empty.summary["errors"] = json!(0);
        assert!(!stalled_single(&empty));
    }
    #[test]
    fn only_a_clean_real_collector_result_finishes_a_mode() {
        let start = Instant::now();
        let reply = || Outcome {
            code: Some(0),
            summary: json!({"feedHttpStatus":304,"errors":0,"backlog":0}),
            interrupted: false,
        };
        assert!(reply().complete());
        assert!(
            !Outcome {
                interrupted: true,
                ..reply()
            }
            .complete()
        );
        assert!(
            !Outcome {
                code: Some(1),
                ..reply()
            }
            .complete()
        );
        let mut state = State {
            mode: Mode::Pve,
            complete: false,
            failures: 0,
            stalled: 0,
            result: Outcome::default(),
            next: start,
        };
        for (index, delay) in [120, 240, 300, 300].into_iter().enumerate() {
            after_outcome(&mut state, start, Outcome::default());
            assert_eq!(state.failures, index as u32 + 1);
            assert_eq!(state.next, start + Duration::from_secs(delay));
        }
        let mut pending = reply();
        pending.summary["backlog"] = json!(1);
        pending.summary["attempted"] = json!(1);
        after_outcome(&mut state, start, pending);
        assert!(!state.complete);
        assert_eq!(state.failures, 0);
        assert_eq!(state.next, start);
        after_outcome(&mut state, start, reply());
        assert!(state.complete);
    }
}
