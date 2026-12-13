use crate::{axis_archive_sync, axis_standings_sync, log_json, shutdown_signal};
use serde_json::{Value, json};
use std::time::Duration;
use url::Url;

struct Options {
    once: bool,
    standings: Vec<String>,
    archive: Vec<String>,
}
fn mock(raw: &str) -> Result<(), &'static str> {
    let url = Url::parse(raw).map_err(|_| "invalid AXIS worker fixture URL")?;
    if url.scheme() == "http"
        && url.host_str() == Some("127.0.0.1")
        && url.port().is_some()
        && url.username().is_empty()
        && url.password().is_none()
        && url.fragment().is_none()
    {
        Ok(())
    } else {
        Err("AXIS worker fixture URLs must be loopback")
    }
}
fn options(args: &[String]) -> Result<Options, &'static str> {
    let (mut once, mut dry) = (false, false);
    let (mut standings, mut archive) = (Vec::new(), Vec::new());
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--once" if !once => once = true,
            "--dry-run" if !dry => dry = true,
            "--standings-url" | "--archive-url" => {
                let target = if arg == "--standings-url" {
                    &mut standings
                } else {
                    &mut archive
                };
                if !target.is_empty() {
                    return Err("duplicate AXIS worker fixture URL");
                }
                let raw = it.next().ok_or("missing AXIS worker fixture URL")?;
                mock(raw)?;
                target.extend(["--url".into(), raw.clone()]);
            }
            _ => return Err("unknown AXIS worker option"),
        }
    }
    if archive.is_empty() != standings.is_empty() {
        return Err("provide both AXIS worker fixture URLs or neither");
    }
    if dry && !once {
        return Err("--dry-run requires --once");
    }
    if dry {
        standings.push("--dry-run".into());
        archive.push("--dry-run".into());
    }
    Ok(Options {
        once,
        standings,
        archive,
    })
}
fn status(value: Result<Value, Box<dyn std::error::Error>>) -> (Value, bool) {
    match value {
        Ok(value) => {
            let success = value["state"] != "partial";
            (value, success)
        }
        Err(_) => (json!({"state":"failed"}), false),
    }
}
async fn cycle(flags: &Options) -> bool {
    let (standings, archive) = tokio::join!(
        axis_standings_sync::run_inner(&flags.standings),
        axis_archive_sync::run_inner(&flags.archive),
    );
    let (standings, a) = status(standings);
    let (archive, b) = status(archive);
    let ok = a && b;
    log_json(
        &json!({"event":"axis_worker_cycle_v1","state":if ok{"ok"}else{"degraded"},
        "standings":standings,"archive":archive}),
    );
    ok
}
#[tokio::main(flavor = "current_thread")]
pub(crate) async fn run(args: &[String]) -> Result<bool, &'static str> {
    let flags = options(args)?;
    if flags.once {
        return Ok(cycle(&flags).await);
    }
    let mut period = tokio::time::interval(Duration::from_secs(30));
    period.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let shutdown = shutdown_signal();
    tokio::pin!(shutdown);
    loop {
        tokio::select! {biased; _=&mut shutdown=>return Ok(true), _=period.tick()=>{}}
        tokio::select! {biased; _=&mut shutdown=>return Ok(true), _=cycle(&flags)=>{}}
    }
}
