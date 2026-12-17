//! Compose the two standalone Rust profile phases under one operator deadline.
use serde_json::{Value, json};
use std::{env, ffi::OsStr, io, path::Path, process::Stdio, time::Duration};
use tokio::{
    io::{AsyncReadExt, BufReader},
    process::Command,
    sync::watch,
    time::{self, Instant},
};
const MAX_RUN_MS: i64 = 5 * 60 * 60_000;
const MIN_REFRESH_MS: i64 = 65_000;
const GRACE: Duration = Duration::from_secs(8);
const MAX_OUTPUT: u64 = 512 * 1024;
type Failure = Box<dyn std::error::Error>;

pub(crate) struct Phase {
    pub(crate) code: Option<i32>,
    pub(crate) report: Value,
    pub(crate) stopped: bool,
    pub(crate) timed_out: bool,
}
impl Phase {
    pub(crate) fn success(&self) -> bool {
        self.code == Some(0) && !self.stopped && !self.timed_out && self.report.is_object()
    }
}
pub(crate) async fn phase(
    bin: &Path,
    args: &[&OsStr],
    deadline: i64,
    vars: &[(&OsStr, &OsStr)],
    mut stop: watch::Receiver<bool>,
) -> Result<Phase, Failure> {
    let remaining = deadline.saturating_sub(crate::now_ms()).max(0);
    if remaining == 0 || *stop.borrow() {
        return Ok(Phase {
            code: None,
            report: Value::Null,
            stopped: *stop.borrow(),
            timed_out: remaining == 0,
        });
    }
    let mut child = Command::new(bin)
        .args(args)
        .envs(vars.iter().copied())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .kill_on_drop(true)
        .spawn()?;
    let stdout = child
        .stdout
        .take()
        .ok_or("native phase stdout could not be opened")?;
    let mut reading = tokio::spawn(async move {
        let mut bytes = Vec::new();
        BufReader::new(stdout)
            .take(MAX_OUTPUT + 1)
            .read_to_end(&mut bytes)
            .await?;
        Ok::<_, io::Error>(bytes)
    });
    let hard = Instant::now() + Duration::from_millis(remaining as u64);
    let (status, stopped, timed_out) = tokio::select! {
        biased;
        _=stop.wait_for(|signal|*signal)=>(crate::profile_drain_rounds::stop_child(&mut child,Instant::now()+GRACE).await,true,false),
        _=time::sleep_until(hard)=>(crate::profile_drain_rounds::stop_child(&mut child,Instant::now()+GRACE).await,false,true),
        completed=child.wait()=>(completed,false,false),
    };
    let report = match time::timeout(GRACE, &mut reading).await {
        Ok(Ok(Ok(bytes))) if bytes.len() as u64 <= MAX_OUTPUT => bytes
            .rsplit(|c| *c == b'\n')
            .find(|line| !line.is_empty())
            .and_then(|line| serde_json::from_slice(line).ok())
            .unwrap_or(Value::Null),
        _ => {
            reading.abort();
            Value::Null
        }
    };
    Ok(Phase {
        code: status?.code(),
        report,
        stopped,
        timed_out,
    })
}
async fn run_night(
    bin: &Path,
    paths: &[&OsStr; 4],
    deadline: i64,
    stop: watch::Receiver<bool>,
) -> Result<(Value, i32), Failure> {
    let deadline_text = deadline.to_string();
    let vars = [(
        OsStr::new("PROFILE_QUEUE_DEADLINE_MS"),
        OsStr::new(&deadline_text),
    )];
    let collectors = phase(
        bin,
        &[OsStr::new("drain-profile-queues"), paths[0], paths[1]],
        deadline,
        &vars,
        stop.clone(),
    )
    .await?;
    if collectors.stopped {
        return Ok((
            json!({"ok":false,"phase":"collectors","reason":"signal","collectors":collectors.report}),
            143,
        ));
    }
    if !collectors.success() || collectors.report["collectorsComplete"] != true {
        return Ok((
            json!({"ok":false,"phase":"collectors","reason":if collectors.timed_out{"deadline"}else{"incomplete"},
            "collectors":collectors.report,"legacyParserRefresh":"not_run"}),
            75,
        ));
    }
    if deadline.saturating_sub(crate::now_ms()) < MIN_REFRESH_MS {
        return Ok((
            json!({"ok":true,"phase":"complete","collectors":collectors.report,"legacyParserRefresh":"short_window"}),
            0,
        ));
    }
    let warmup = phase(
        bin,
        &[
            OsStr::new("refresh-profile-parser-debt"),
            paths[0],
            paths[1],
            paths[2],
            paths[3],
        ],
        deadline,
        &vars,
        stop,
    )
    .await?;
    let ok = warmup.success()
        && warmup.report["stopped"] == false
        && warmup.report["processed"].is_u64()
        && warmup.report["bounded"].is_boolean();
    let code = if warmup.stopped {
        143
    } else if ok {
        0
    } else {
        1
    };
    Ok((
        json!({"ok":ok,"phase":if ok{"complete"}else{"parser_refresh"},"collectors":collectors.report,
        "legacyParserRefresh":warmup.report,"reason":if warmup.stopped{"signal"}else if warmup.timed_out{"deadline"}else if ok{"complete"}else{"refresh_failed"}}),
        code,
    ))
}
pub(crate) fn run() -> i32 {
    let args: Vec<_> = env::args_os().skip(2).collect();
    let [players, progression, checkpoint, lock] = args.as_slice() else {
        eprintln!(
            "usage: tarkov-backend run-native-profile-night PLAYERS PROGRESSION CHECKPOINT LOCK"
        );
        return 2;
    };
    let result = (|| -> Result<(Value, i32), Failure> {
        let now = crate::now_ms();
        let limit = now.saturating_add(MAX_RUN_MS);
        let deadline = crate::pve_queue::numeric(
            "PROFILE_QUEUE_DEADLINE_MS",
            limit,
            1,
            9_007_199_254_740_991i64,
        )?
        .min(limit);
        let bin = env::current_exe()?;
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        rt.block_on(async {
            let (send, stop) = watch::channel(false);
            let task = tokio::spawn(async move {
                crate::shutdown_signal().await;
                let _ = send.send(true);
                std::future::pending::<()>().await;
            });
            let result = run_night(
                &bin,
                &[players, progression, checkpoint, lock],
                deadline,
                stop,
            )
            .await;
            task.abort();
            result
        })
    })();
    match result {
        Ok((summary, code)) => {
            crate::log_json(&summary);
            code
        }
        Err(error) => {
            eprintln!("native profile night failed: {error}");
            1
        }
    }
}
