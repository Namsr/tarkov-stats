use super::{Failure, Mode, Options, capture, connect, scan, truthy};
use crate::{
    now_ms, pve_feed, seasonal_operator::Cycle, snapshot_normalization::Mode as Persistent,
    tarkov_profile_parser, tracked_pve_http::Source,
};
use rusqlite::Connection;
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    env,
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    path::{Path, PathBuf},
    time::Duration,
};
use tokio::{
    sync::watch,
    time::{self, Instant},
};

const MODES: [Mode; 4] = [Mode::Regular, Mode::Pve, Mode::Arena, Mode::Seasonal];
const MAX_CHECKPOINT: u64 = 16 * 1024 * 1024;
const MAX_SCAN: usize = 100_000;
const RATE: Duration = Duration::from_secs(1);

fn load_json(path: &Path) -> Result<Value, Failure> {
    let mut buffer = Vec::new();
    File::open(path)?
        .take(MAX_CHECKPOINT + 1)
        .read_to_end(&mut buffer)?;
    if buffer.len() as u64 > MAX_CHECKPOINT {
        return Err("parser refresh state exceeds 16 MiB".into());
    }
    Ok(serde_json::from_slice(&buffer)?)
}
struct Lock {
    path: PathBuf,
    token: String,
}
impl Lock {
    fn acquire(path: &Path) -> Result<Self, Failure> {
        let token = pve_feed::token()?;
        let mut file = private_file(path)?;
        let locked = Self {
            path: path.to_owned(),
            token,
        };
        if let Err(error) = writeln!(
            file,
            "{}",
            json!({"pid":std::process::id(),"token":locked.token,"startedAt":now_ms()})
        )
        .and_then(|_| file.sync_all())
        {
            // This process created the file exclusively, but its token could
            // not be committed. Keep that uncertain lock for operator review.
            return Err(error.into());
        }
        Ok(locked)
    }
}
impl Drop for Lock {
    fn drop(&mut self) {
        if load_json(&self.path).is_ok_and(|value| value["token"] == self.token) {
            let _ = fs::remove_file(&self.path);
        }
    }
}
fn private_file(path: &Path) -> std::io::Result<File> {
    let mut options = OpenOptions::new();
    options.create_new(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(path)
}
fn save(path: &Path, state: &mut Value) -> Result<(), Failure> {
    let parent = path
        .parent()
        .filter(|v| !v.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let name = path.file_name().ok_or("invalid checkpoint path")?;
    let token = pve_feed::token()?;
    let mut temporary = name.to_os_string();
    temporary.push(format!(".native-{token}.tmp"));
    let temporary = parent.join(temporary);
    state["updatedAt"] = json!(now_ms());
    let bytes = serde_json::to_vec(state)?;
    if bytes.len() as u64 + 1 > MAX_CHECKPOINT {
        return Err("parser checkpoint exceeds 16 MiB".into());
    }
    let mut staged = private_file(&temporary)?;
    let result = (|| -> Result<(), Failure> {
        staged.write_all(&bytes)?;
        staged.write_all(b"\n")?;
        staged.sync_all()?;
        drop(staged);
        fs::rename(&temporary, path)?;
        #[cfg(unix)]
        File::open(parent)?.sync_all()?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(temporary);
    }
    result
}
fn checkpoint(path: &Path) -> Result<Value, Failure> {
    if let Err(error) = path.symlink_metadata() {
        return if error.kind() == std::io::ErrorKind::NotFound {
            Ok(json!({"version":1,"skipped":{},"modes":{}}))
        } else {
            Err(error.into())
        };
    }
    if !path.symlink_metadata()?.is_file() {
        return Err("parser checkpoint must be a regular file".into());
    }
    let saved = load_json(path)?;
    if saved["version"] != 1 || !saved["skipped"].is_object() || !saved["modes"].is_object() {
        return Err("unsupported parser refresh checkpoint".into());
    }
    Ok(saved)
}
fn increment(state: &mut Value, mode: &str, key: &str) {
    let next = state["modes"][mode][key]
        .as_u64()
        .unwrap_or(0)
        .saturating_add(1);
    state["modes"][mode][key] = json!(next);
}
fn ensure_mode(state: &mut Value, mode: &str) {
    if !state["modes"][mode].is_object() {
        state["modes"][mode] = json!({"attempted":0,"completed":0,"skipped":0});
    }
}
async fn load_pve_versions(db: &Connection, source: &Source) -> Result<HashMap<i64, i64>, Failure> {
    let missing=db.prepare("SELECT p.aid FROM mode_players p WHERE p.mode='pve' AND
      COALESCE(p.profile_updated_at,0)=0 AND NOT EXISTS(SELECT 1 FROM excluded_players e WHERE e.aid=p.aid) AND
      CASE WHEN json_valid(p.stats_json) THEN COALESCE(json_extract(p.stats_json,'$.pvpStatsParserVersion'),0)
      ELSE 0 END < ?1 ORDER BY p.aid LIMIT ?2")?.query_map(
        rusqlite::params![Mode::Pve.parser(),MAX_SCAN as i64],|row|row.get::<_,i64>(0),
    )?.collect::<rusqlite::Result<HashSet<_>>>()?;
    let mut versions = HashMap::new();
    if missing.is_empty() {
        return Ok(versions);
    }
    let mut feed = pve_feed::download(
        &source.client,
        &source.feed_url(Persistent::Pve),
        &pve_feed::Validators::default(),
        now_ms(),
    )
    .await?;
    let body = feed
        .read()
        .ok_or("PvE parser replay requires the current versions feed")?;
    pve_feed::feed_entries(body, |key, raw| {
        if let Ok(aid) = key.parse::<i64>()
            && missing.contains(&aid)
        {
            let item: Value =
                serde_json::from_str(raw.get()).map_err(|_| "invalid PvE version record")?;
            if let Some(version) = tarkov_profile_parser::profile_updated_at(&item) {
                versions.insert(aid, version);
            }
        }
        Ok(())
    })?;
    Ok(versions)
}

struct Paths<'a> {
    players: &'a Path,
    progression: &'a Path,
    checkpoint: &'a Path,
    lock: &'a Path,
}
#[derive(Clone, Copy)]
struct Budget {
    profiles: usize,
    end: Instant,
    attempts: usize,
}
enum Interrupt {
    Stopped,
    Bounded,
    Failed,
}
async fn guarded<T>(
    end: Instant,
    cancel: &mut watch::Receiver<bool>,
    task: impl Future<Output = T>,
) -> Result<T, Interrupt> {
    tokio::select! {
        biased;
        _=cancel.wait_for(|signal|*signal)=>Err(Interrupt::Stopped),
        _=time::sleep_until(end)=>Err(Interrupt::Bounded),
        result=task=>Ok(result)
    }
}
struct Replay<'a, 'b> {
    paths: &'a Paths<'b>,
    source: Source,
    budget: Budget,
    pace: Instant,
    cancel: watch::Receiver<bool>,
    state: Value,
    processed: usize,
}
impl Replay<'_, '_> {
    async fn attempt(
        &mut self,
        mode: Mode,
        cycle: Option<&str>,
        aid: i64,
        version: i64,
    ) -> Result<Value, Interrupt> {
        let mut wait = Instant::now();
        for index in 0..self.budget.attempts {
            guarded(
                self.budget.end,
                &mut self.cancel,
                time::sleep_until(self.pace.max(wait)),
            )
            .await?;
            self.pace = Instant::now() + RATE;
            let response = guarded(
                self.budget.end,
                &mut self.cancel,
                capture::capture(
                    &self.source,
                    self.paths.players,
                    self.paths.progression,
                    mode,
                    cycle,
                    aid,
                    version,
                ),
            )
            .await?;
            if let Ok(value) = response
                && value["outcome"] != "retryable"
            {
                return Ok(value);
            }
            wait = Instant::now() + Duration::from_secs((1u64 << index.min(5)).min(30));
        }
        Err(Interrupt::Failed)
    }
    async fn refresh(&mut self) -> Result<(), Interrupt> {
        let db =
            connect(self.paths.players, self.paths.progression).map_err(|_| Interrupt::Failed)?;
        let active = Cycle::settings(now_ms());
        let modes = if crate::night_scope::offseason() {
            &MODES[..3]
        } else {
            &MODES[..]
        };
        let start = modes
            .iter()
            .position(|mode| self.state["nextMode"] == mode.name())
            .unwrap_or(0);
        let mode_count = if active.is_some() { 4 } else { 3 };
        let cap_per_mode = self.budget.profiles.div_ceil(mode_count);
        for offset in 0..modes.len() {
            let index = (start + offset) % modes.len();
            let mode = modes[index];
            let cycle = if mode == Mode::Seasonal {
                let Some(cycle) = &active else {
                    continue;
                };
                Some(cycle.id())
            } else {
                None
            };
            if self.processed >= self.budget.profiles || Instant::now() >= self.budget.end {
                return Err(Interrupt::Bounded);
            }
            if *self.cancel.borrow() {
                return Err(Interrupt::Stopped);
            }
            let versions = if mode == Mode::Pve {
                guarded(
                    self.budget.end,
                    &mut self.cancel,
                    load_pve_versions(&db, &self.source),
                )
                .await?
                .map_err(|_| Interrupt::Failed)?
            } else {
                HashMap::new()
            };
            let view = db.unchecked_transaction().map_err(|_| Interrupt::Failed)?;
            let previous = self.state["modes"][mode.name()]["nativeCursor"].clone();
            let mut opts = Options {
                checkpoint: self.state.clone(),
                pve_versions: versions,
                cursor: serde_json::from_value(previous).map_err(|_| Interrupt::Failed)?,
            };
            // Old checkpoint scanAid/lastAid can be from a previous cycle.
            // Reset the native continuation when the Seasonal cycle changes.
            if mode == Mode::Seasonal
                && self.state["modes"][mode.name()]["nativeCycle"] != json!(cycle)
            {
                opts.cursor = None;
                opts.checkpoint["modes"][mode.name()] = json!({});
            }
            let batch = scan(
                &view,
                mode,
                cycle,
                &opts,
                cap_per_mode.min(self.budget.profiles - self.processed),
                MAX_SCAN,
            )
            .map_err(|_| Interrupt::Failed)?;
            drop(view);
            let name = mode.name();
            ensure_mode(&mut self.state, name);
            let candidates = batch["candidates"].as_array().ok_or(Interrupt::Failed)?;
            self.state["nextMode"] = json!(modes[(index + 1) % modes.len()].name());
            for candidate in candidates {
                let aid = candidate["aid"].as_i64().ok_or(Interrupt::Failed)?;
                let version = candidate["sourceVersion"]
                    .as_i64()
                    .and_then(|v| tarkov_profile_parser::profile_updated_at(&json!(v)))
                    .ok_or(Interrupt::Failed)?;
                let stored_version = candidate["sourceVersion"]
                    .as_i64()
                    .ok_or(Interrupt::Failed)?;
                let key = format!(
                    "{name}:{}:{aid}:{stored_version}:parser-{}",
                    cycle.unwrap_or("persistent"),
                    mode.parser()
                );
                if truthy(&self.state["skipped"][&key]) {
                    continue;
                }
                let response = match self.attempt(mode, cycle, aid, version).await {
                    Ok(response) => response,
                    Err(Interrupt::Failed) => {
                        // Keep the failure eligible but allow the next run to visit the
                        // other modes and identities before this one comes around again.
                        increment(&mut self.state, name, "attempted");
                        self.state["modes"][name]["lastAid"] = json!(aid);
                        self.state["modes"][name]["scanAid"] = Value::Null;
                        self.state["modes"][name]["nativeCursor"] = Value::Null;
                        self.state["modes"][name]["lastError"] =
                            json!("native parser capture failed");
                        save(self.paths.checkpoint, &mut self.state)
                            .map_err(|_| Interrupt::Failed)?;
                        return Err(Interrupt::Failed);
                    }
                    Err(reason) => return Err(reason),
                };
                increment(&mut self.state, name, "attempted");
                if response["outcome"] == "skipped" {
                    increment(&mut self.state, name, "skipped");
                    self.state["skipped"][key] = json!({"outcome":response["state"],"at":now_ms()});
                } else {
                    increment(&mut self.state, name, "completed");
                }
                self.state["modes"][name]["lastAid"] = json!(aid);
                self.processed += 1;
                self.state["modes"][name]["lastError"] = Value::Null;
                save(self.paths.checkpoint, &mut self.state).map_err(|_| Interrupt::Failed)?;
            }
            self.state["modes"][name]["nativeCursor"] = batch["nextCursor"].clone();
            self.state["modes"][name]["nativeCycle"] = json!(cycle);
            if batch["completeScan"] == true {
                self.state["modes"][name]["scanAid"] = json!(0);
            }
            save(self.paths.checkpoint, &mut self.state).map_err(|_| Interrupt::Failed)?;
        }
        Ok(())
    }
}
pub(crate) fn run() -> i32 {
    let argv: Vec<_> = env::args_os().skip(2).collect();
    let [players, progression, state, lock] = argv.as_slice() else {
        eprintln!(
            "usage: tarkov-backend refresh-profile-parser-debt PLAYERS PROGRESSION CHECKPOINT LOCK"
        );
        return 2;
    };
    let paths = Paths {
        players: Path::new(players),
        progression: Path::new(progression),
        checkpoint: Path::new(state),
        lock: Path::new(lock),
    };
    if paths.checkpoint == paths.lock {
        eprintln!("parser refresh checkpoint and lock must be different");
        return 2;
    }
    let report = (|| -> Result<(Value, i32), Failure> {
        let limit =
            crate::pve_queue::numeric("LEADERBOARD_WARMUP_MAX_PROFILES", 100usize, 1, 1_000)?;
        let millis =
            crate::pve_queue::numeric("LEADERBOARD_WARMUP_MAX_RUN_MS", 180_000u64, 1_000, 900_000)?;
        let tries = crate::pve_queue::numeric("LEADERBOARD_WARMUP_MAX_RETRIES", 3usize, 0, 10)? + 1;
        let deadline = crate::pve_queue::numeric(
            "PROFILE_QUEUE_DEADLINE_MS",
            now_ms() + millis as i64,
            1,
            super::MAX_AID,
        )?;
        let absolute = millis.min(deadline.saturating_sub(now_ms()).max(0) as u64);
        if absolute == 0 {
            return Ok((json!({"processed":0,"bounded":true,"stopped":false}), 0));
        }
        let _lock = Lock::acquire(paths.lock)
            .map_err(|_| "parser refresh lock is already held or cannot be created")?;
        let stored = checkpoint(paths.checkpoint)?;
        let source = Source::connect().ok_or("public profile source unavailable")?;
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        Ok(runtime.block_on(async{
            let(start,stop)=(Instant::now(),tokio::spawn(async{
                crate::shutdown_signal().await;
            }));
            let (send,cancel)=watch::channel(false);
            let stop=tokio::spawn(async move{let _=stop.await;let _=send.send(true);std::future::pending::<()>().await;});
            let mut task=Replay{paths:&paths,source,budget:Budget{profiles:limit,end:start+Duration::from_millis(absolute),attempts:tries},
                pace:start,cancel,state:stored,processed:0};
            let result=task.refresh().await;
            stop.abort();
            let (bounded,stopped,code)=match result{
                Ok(())=>(task.processed>=limit,false,0),
                Err(Interrupt::Bounded)=>(true,false,0),
                Err(Interrupt::Stopped)=>(false,true,143),
                Err(Interrupt::Failed)=>(false,false,1),
            };
            (json!({"processed":task.processed,"bounded":bounded,"stopped":stopped,"failed":code==1}),code)
        }))
    })();
    match report {
        Ok((summary, code)) => {
            crate::log_json(&summary);
            code
        }
        Err(error) => {
            eprintln!("native parser refresh failed: {error}");
            1
        }
    }
}
