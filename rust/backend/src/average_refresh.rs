//! Offline one-shot average computation, validation and publication.
use crate::{
    average_writer::{self, Batch, MAX_INPUT},
    leaderboard,
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{collections::BTreeMap, path::Path, process::Stdio, time::Duration};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

type Failure = Box<dyn std::error::Error>;
pub(super) const DEFAULT_BUDGET_MS: u64 = 120_000;
const HISTOGRAM_BINS: u64 = 36;
type Payloads = BTreeMap<String, Value>;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Reply {
    id: u64,
    #[serde(default, deserialize_with = "present_result")]
    result: Option<Value>,
    error: Option<String>,
}
fn present_result<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<Value>, D::Error> {
    Value::deserialize(d).map(Some)
}
async fn calculate(
    executable: &Path,
    source: &Path,
    scope: &str,
    started: i64,
    timeout: u64,
) -> Result<Payloads, Failure> {
    if !executable.is_file() || !source.is_file() {
        return Err("native average calculation requires existing worker and source files".into());
    }
    let (kind, mode, args, source_env) = if let Some(cycle) = scope.strip_prefix("seasonal:") {
        (
            "seasonal_publication",
            "seasonal",
            json!([cycle, started]),
            "PROGRESSION_SQLITE_PATH",
        )
    } else if scope == "arena" {
        ("arena_publication", "arena", json!([]), "SQLITE_PATH")
    } else {
        (
            "persistent_publication",
            scope,
            json!([HISTOGRAM_BINS, started]),
            "SQLITE_PATH",
        )
    };
    let mut result = worker_request(
        executable,
        source,
        source_env,
        json!({"kind":kind,"mode":mode,"args":args}),
        timeout,
        MAX_INPUT,
    )
    .await?;
    if kind == "seasonal_publication" {
        result = result
            .get_mut("payloads")
            .ok_or("invalid Seasonal average batch")?
            .take();
    }
    serde_json::from_value(result).map_err(|_| "invalid average variant payload collection".into())
}
pub(super) async fn worker_request(
    executable: &Path,
    source: &Path,
    source_env: &str,
    job: Value,
    timeout: u64,
    limit: u64,
) -> Result<Value, Failure> {
    if !executable.is_file() || !source.is_file() {
        return Err("native calculation requires existing worker and source files".into());
    }
    let request = json!({"id":1,"version":1,"args":[job]});
    let mut bytes = serde_json::to_vec(&request)?;
    bytes.push(b'\n');
    let job = async {
        let mut child = tokio::process::Command::new(std::path::absolute(executable)?)
            .env(source_env, std::path::absolute(source)?)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()?;
        let mut input = child
            .stdin
            .take()
            .ok_or("native worker input unavailable")?;
        input.write_all(&bytes).await?;
        input.shutdown().await?;
        drop(input);
        let mut raw = Vec::new();
        child
            .stdout
            .take()
            .ok_or("native worker output unavailable")?
            .take(limit + 1)
            .read_to_end(&mut raw)
            .await?;
        if raw.len() as u64 > limit {
            return Err("native worker response exceeded its output limit".into());
        }
        if !child.wait().await?.success() {
            return Err("native worker exited unsuccessfully".into());
        }
        if raw.last() != Some(&b'\n') {
            return Err("native worker reply was truncated".into());
        }
        let reply: Reply =
            serde_json::from_slice(&raw).map_err(|_| "invalid native worker reply")?;
        if reply.id != 1 || reply.error.is_some() {
            return Err("native worker did not produce the requested scope".into());
        }
        reply
            .result
            .ok_or_else(|| "native worker reply did not contain a result".into())
    };
    tokio::time::timeout(Duration::from_millis(timeout), job)
        .await
        .map_err(|_| "native worker timed out")?
}
fn scope_ok(scope: &str) -> bool {
    if matches!(scope, "regular" | "pve" | "arena") {
        return true;
    }
    let config = crate::config::Config::from_env();
    scope
        .strip_prefix("seasonal:")
        .is_some_and(|cycle| config.leaderboard_cycle() == Some(cycle))
}
pub(super) fn run_job(
    scope: String,
    source: &Path,
    dest: &Path,
    worker: &Path,
    timeout: u64,
) -> Result<Value, Failure> {
    if !scope_ok(&scope) {
        return Err("unsupported average scope or inactive Seasonal cycle".into());
    }
    if !source.is_file() || !dest.is_file() || leaderboard::publication_same_file(source, dest)? {
        return Err(
            "average refresh requires distinct existing source and publication databases".into(),
        );
    }
    let started_at = crate::now_ms();
    let expected_current = average_writer::current(dest, &scope)?;
    let result = (|| {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        let payloads = rt.block_on(calculate(worker, source, &scope, started_at, timeout))?;
        average_writer::publish(
            dest,
            Batch {
                scope: scope.clone(),
                expected_current,
                started_at,
                generated_at: crate::now_ms().max(started_at),
                payloads,
            },
        )
    })();
    if result.is_err() {
        let _ = average_writer::mark_failure(dest, &scope, expected_current, started_at);
    }
    result
}
pub(crate) fn run() -> i32 {
    let mut args = std::env::args_os().skip(2);
    let scope = args.next().and_then(|v| v.into_string().ok());
    let source = args.next();
    let dest = args.next();
    let worker = args.next();
    let supplied = args.next();
    let timeout = supplied
        .as_ref()
        .and_then(|v| v.to_str())
        .and_then(|s| s.parse::<u64>().ok())
        .filter(|t| (1..=DEFAULT_BUDGET_MS).contains(t));
    let (Some(scope), Some(source), Some(dest), Some(worker), None) =
        (scope, source, dest, worker, args.next())
    else {
        eprintln!(
            "refresh-average-publication SCOPE SOURCE_SQLITE PUBLICATION_SQLITE RUST_WORKER [TIMEOUT_MS]"
        );
        return 2;
    };
    if supplied.is_some() && timeout.is_none() {
        eprintln!("invalid average worker timeout");
        return 2;
    }
    match run_job(
        scope,
        Path::new(&source),
        Path::new(&dest),
        Path::new(&worker),
        timeout.unwrap_or(DEFAULT_BUDGET_MS),
    ) {
        Ok(value) => {
            println!("{value}");
            0
        }
        Err(e) => {
            eprintln!("native average publication failed: {e}");
            1
        }
    }
}
