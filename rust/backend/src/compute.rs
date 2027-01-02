use serde_json::{Value, json};
#[path = "../../shared/native_worker_contract.rs"]
mod worker_contract;

use std::{collections::VecDeque, env, process::Stdio, sync::Arc, time::Duration};
use tokio::{
    io::{AsyncBufRead, AsyncBufReadExt, AsyncWriteExt, BufReader},
    process::{Child, ChildStdin, ChildStdout, Command},
    sync::{Mutex, OwnedSemaphorePermit, Semaphore, mpsc, oneshot, watch},
    time::{Instant, timeout_at},
};

const REQUEST_LIMIT: usize = 65_536;
const RESPONSE_LIMIT: usize = 1024 * 1024;
// Producer caps the stored result at 9 MiB; reserve space for its reply envelope.
const STORED_PROFILE_RESPONSE_LIMIT: usize = 9 * 1024 * 1024 + 1024;

#[derive(Clone, Debug)]
pub struct Failure {
    pub reason: &'static str,
    pub message: String,
}
impl Failure {
    fn new(reason: &'static str, message: impl Into<String>) -> Self {
        Self {
            reason,
            message: message.into(),
        }
    }
}
#[derive(Clone, Debug)]
pub struct Computed {
    pub value: Value,
    pub queue_ms: u64,
    pub worker_ms: u64,
}
// A valid frame is not sufficient: successful results must belong to the
// requested player/cycle before they can become a durable public answer.
pub fn valid_lookup(value: &Value, input: &Value) -> bool {
    let Some(available) = value.get("available").and_then(Value::as_bool) else {
        return false;
    };
    let Some(result) = value.get("result") else {
        return false;
    };
    if result.is_null() {
        return true;
    }
    if !available || !result.is_object() {
        return false;
    }
    let Some(aid) = input.get("aid").and_then(Value::as_i64) else {
        return false;
    };
    let Some(cycle) = input.get("cycleId").and_then(Value::as_str) else {
        return false;
    };
    result.get("mode").and_then(Value::as_str) == Some("seasonal")
        && result.get("aid").and_then(Value::as_i64) == Some(aid)
        && result.get("cycleId").and_then(Value::as_str) == Some(cycle)
        && result.get("identity").is_some_and(|identity| {
            identity.get("mode").and_then(Value::as_str) == Some("seasonal")
                && identity.get("aid").and_then(Value::as_i64) == Some(aid)
                && identity.get("cycleId").and_then(Value::as_str) == Some(cycle)
        })
}
#[derive(Clone, Copy)]
pub enum Kind {
    Contract,
    Baseline,
    Seasonal,
    SeasonalAverage,
    SeasonalMetrics,
    ArenaCohort,
    ArenaRisk,
    ArenaPopulation,
    PersistentAverage,
    PersistentCohort,
    PersistentMetrics,
    StoredRegularProfile,
    AchievementBaseline,
    AchievementMetadata,
}
impl Kind {
    pub fn from_job(job: &Value) -> Option<Self> {
        match job.get("kind")?.as_str()? {
            "native_worker_contract" => Some(Self::Contract),
            "baseline" => Some(Self::Baseline),
            "seasonal" => Some(Self::Seasonal),
            "seasonal_average" => Some(Self::SeasonalAverage),
            "seasonal_metrics" => Some(Self::SeasonalMetrics),
            "arena" => Some(Self::ArenaCohort),
            "arena_risk" => Some(Self::ArenaRisk),
            "arena_population" => Some(Self::ArenaPopulation),
            "persistent_average" => Some(Self::PersistentAverage),
            "persistent" => Some(Self::PersistentCohort),
            "persistent_metrics" => Some(Self::PersistentMetrics),
            "stored_pvp_snapshot_v2" => Some(Self::StoredRegularProfile),
            "achievement_baseline" => Some(Self::AchievementBaseline),
            "achievement_metadata" => Some(Self::AchievementMetadata),
            _ => None,
        }
    }
    pub fn name(self) -> &'static str {
        match self {
            Self::Contract => "native_worker_contract",
            Self::Baseline => "baseline",
            Self::Seasonal => "seasonal",
            Self::SeasonalAverage => "seasonal_average",
            Self::SeasonalMetrics => "seasonal_metrics",
            Self::ArenaCohort => "arena",
            Self::ArenaRisk => "arena_risk",
            Self::ArenaPopulation => "arena_population",
            Self::PersistentAverage => "persistent_average",
            Self::PersistentCohort => "persistent",
            Self::PersistentMetrics => "persistent_metrics",
            Self::StoredRegularProfile => "stored_pvp_snapshot_v2",
            Self::AchievementBaseline => "achievement_baseline",
            Self::AchievementMetadata => "achievement_metadata",
        }
    }
    fn response_limit(self) -> usize {
        match self {
            Self::StoredRegularProfile => STORED_PROFILE_RESPONSE_LIMIT,
            _ => RESPONSE_LIMIT,
        }
    }
    pub fn ttl_ms(self) -> f64 {
        match self {
            Self::Contract => 0.0,
            Self::Baseline => 60_000.0,
            Self::StoredRegularProfile => 0.0,
            Self::Seasonal | Self::AchievementBaseline => 300000.0,
            Self::AchievementMetadata => 21600000.0,
            Self::ArenaRisk => 18000000.0,
            Self::ArenaCohort
            | Self::ArenaPopulation
            | Self::PersistentAverage
            | Self::PersistentCohort
            | Self::PersistentMetrics
            | Self::SeasonalAverage
            | Self::SeasonalMetrics => 900000.0,
        }
    }
    fn deadline_ms(self) -> u64 {
        match self {
            Self::Contract => 2_000,
            Self::PersistentAverage => 30_000,
            _ => 15_000,
        }
    }
    pub fn valid(self, value: &Value, job: &Value) -> bool {
        let Some(input) = job.get("args").and_then(|args| args.get(0)) else {
            return false;
        };
        match self {
            Self::StoredRegularProfile => input.as_i64().is_some_and(|aid| {
                (1..=9_007_199_254_740_991).contains(&aid)
                    && (value.is_null()
                        || (value["aid"].as_i64() == Some(aid)
                            && value["mode"] == "regular"
                            && value["stats"].is_object()
                            && value["achievementIds"]
                                .as_array()
                                .is_some_and(|ids| ids.iter().all(Value::is_string))
                            && ["id", "capturedAt", "upstreamUpdatedAt", "seriesId"]
                                .iter()
                                .all(|key| value[*key].as_i64().is_some())))
            }),
            Self::Contract => {
                input.as_u64() == Some(1)
                    && value.as_str() == Some(worker_contract::NATIVE_WORKER_CONTRACT)
            }
            Self::Baseline => crate::baseline::valid(value),
            Self::Seasonal => valid_lookup(value, input),
            Self::SeasonalAverage => crate::seasonal_population::valid_cached(value, job, false),
            Self::SeasonalMetrics => crate::seasonal_population::valid_cached(value, job, true),
            Self::ArenaCohort => crate::arena_cohort::valid_result(value, &job["args"]),
            Self::ArenaRisk => crate::arena_risk_native::valid(value, &job["args"]),
            Self::ArenaPopulation => value.is_null() || crate::arena::valid_result(value, input),
            Self::PersistentAverage => crate::persistent::valid_average(value, job),
            Self::PersistentCohort => {
                let mode = job["mode"]
                    .as_str()
                    .filter(|m| matches!(*m, "regular" | "pve"));
                let aid = job["args"][2].as_i64().filter(|id| *id > 0);
                mode.is_some()
                    && aid.is_some()
                    && value["mode"].as_str() == mode
                    && value["aid"].as_i64() == aid
                    && value["cycleId"] == "persistent"
                    && value["identity"]["aid"].as_i64() == aid
                    && value["identity"]["mode"].as_str() == mode
                    && value["identity"]["cycleId"] == "persistent"
                    && value["dimension"] == job["args"][3]
                    && value["averages"].is_object()
            }
            Self::PersistentMetrics => crate::persistent::valid_metrics(value, job),
            Self::AchievementBaseline => crate::achievements::valid_baseline(value, job),
            Self::AchievementMetadata => crate::reference::valid_metadata(value, job),
        }
    }
    fn valid_worker(self, value: &Value, job: &Value) -> bool {
        match self {
            Self::SeasonalAverage => crate::seasonal_population::valid_worker(value, job, false),
            Self::SeasonalMetrics => crate::seasonal_population::valid_worker(value, job, true),
            _ => self.valid(value, job),
        }
    }
    pub fn accepted(self, value: &Value) -> bool {
        match self {
            Self::Seasonal => {
                value.get("available").and_then(Value::as_bool) == Some(true)
                    && value.get("result").is_some_and(|value| !value.is_null())
            }
            Self::StoredRegularProfile => false,
            Self::Contract => value.as_str() == Some(worker_contract::NATIVE_WORKER_CONTRACT),
            Self::Baseline
            | Self::ArenaCohort
            | Self::ArenaPopulation
            | Self::ArenaRisk
            | Self::PersistentMetrics
            | Self::PersistentCohort
            | Self::SeasonalMetrics => !value.is_null(),
            Self::SeasonalAverage => value.get("status").and_then(Value::as_str) == Some("ready"),
            Self::AchievementMetadata => value.as_array().is_some_and(|values| !values.is_empty()),
            Self::AchievementBaseline | Self::PersistentAverage => {
                value.get("storage").and_then(Value::as_str) == Some("sqlite")
            }
        }
    }
}
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum QueueClass {
    Interactive,
    Normal,
}

struct Job {
    args: Value,
    class: QueueClass,
    queued: Instant,
    deadline: Instant,
    reply: oneshot::Sender<Result<Computed, Failure>>,
    _permit: OwnedSemaphorePermit,
}
impl Job {
    fn is_abandoned_snapshot(&self) -> bool {
        self.reply.is_closed()
            && matches!(Kind::from_job(&self.args), Some(Kind::StoredRegularProfile))
    }
}
// Only explicitly marked single Arena/stored-profile reads may bypass normal
// work. Normal jobs (including batch and expensive population computations)
// retain their shared FIFO. An old normal head is not overtaken, and normal
// work gets a turn every third dispatch while both classes have work.
// Age is evaluated at dispatch, not a bound for an already running job.
const NORMAL_BYPASS_AGE: Duration = Duration::from_millis(500);
#[derive(Default)]
struct PendingJobs {
    interactive: VecDeque<Job>,
    normal: VecDeque<Job>,
    consecutive_interactive: usize,
}

impl PendingJobs {
    fn push(&mut self, job: Job) {
        match job.class {
            QueueClass::Interactive => self.interactive.push_back(job),
            QueueClass::Normal => self.normal.push_back(job),
        }
    }

    fn pop(&mut self, now: Instant) -> Option<Job> {
        let older_normal = self
            .normal
            .front()
            .zip(self.interactive.front())
            .is_some_and(|(normal, high)| {
                normal.queued <= high.queued
                    && now.saturating_duration_since(normal.queued) >= NORMAL_BYPASS_AGE
            });
        if self.normal.is_empty() {
            self.consecutive_interactive = 0;
            self.interactive.pop_front()
        } else if self.interactive.is_empty() || older_normal || self.consecutive_interactive >= 2 {
            self.consecutive_interactive = 0;
            self.normal.pop_front()
        } else {
            self.consecutive_interactive += 1;
            self.interactive.pop_front()
        }
    }

    fn is_empty(&self) -> bool {
        self.interactive.is_empty() && self.normal.is_empty()
    }
}

struct Session {
    child: Child,
    input: ChildStdin,
    output: BufReader<ChildStdout>,
}
impl Session {
    fn launch(executable: &str, args: &[String]) -> Result<Self, Failure> {
        #[cfg(unix)]
        let mut command = {
            let mut command = Command::new("nice");
            command.args(["-n", "19", executable]);
            command
        };
        #[cfg(not(unix))]
        let mut command = Command::new(executable);
        command
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .kill_on_drop(true);
        #[cfg(windows)]
        command.creation_flags(0x08000000 | 0x00000040);
        let mut child = command
            .spawn()
            .map_err(|error| Failure::new("worker_spawn", error.to_string()))?;
        let input = child
            .stdin
            .take()
            .ok_or_else(|| Failure::new("worker_io", "Worker stdin unavailable"))?;
        let output = BufReader::new(
            child
                .stdout
                .take()
                .ok_or_else(|| Failure::new("worker_io", "Worker stdout unavailable"))?,
        );
        Ok(Self {
            child,
            input,
            output,
        })
    }
    async fn exchange(&mut self, id: u64, args: &Value) -> Result<Value, Failure> {
        let mut frame = serde_json::to_vec(&json!({"version":1,"id":id,"args":[args]}))
            .map_err(|error| Failure::new("protocol", error.to_string()))?;
        frame.push(b'\n');
        if frame.len() > REQUEST_LIMIT {
            return Err(Failure::new("protocol", "Worker request exceeds64KiB"));
        }
        self.input
            .write_all(&frame)
            .await
            .map_err(|error| Failure::new("worker_io", error.to_string()))?;
        self.input
            .flush()
            .await
            .map_err(|error| Failure::new("worker_io", error.to_string()))?;
        let limit = Kind::from_job(args).map_or(RESPONSE_LIMIT, Kind::response_limit);
        let frame = read_frame(&mut self.output, limit).await?;
        let reply: Value = serde_json::from_slice(&frame)
            .map_err(|_| Failure::new("protocol", "Invalid worker JSON"))?;
        if reply.get("id").and_then(Value::as_u64) != Some(id) {
            return Err(Failure::new("protocol", "Worker reply identity mismatch"));
        }
        match (reply.get("result"), reply.get("error")) {
            (Some(value), None) => {
                if !Kind::from_job(args).is_some_and(|kind| kind.valid_worker(value, args)) {
                    return Err(Failure::new(
                        "protocol",
                        "Invalid worker result identity or shape",
                    ));
                }
                Ok(value.clone())
            }
            (None, Some(Value::String(error))) => Err(Failure::new(
                "calculation_error",
                error.chars().take(512).collect::<String>(),
            )),
            _ => Err(Failure::new("protocol", "Invalid worker reply envelope")),
        }
    }
    async fn stop(mut self) {
        let _ = self.child.kill().await;
        let _ = self.child.wait().await;
    }
}
async fn read_frame(
    reader: &mut (impl AsyncBufRead + Unpin),
    limit: usize,
) -> Result<Vec<u8>, Failure> {
    let mut frame = Vec::with_capacity(4096);
    loop {
        let bytes = reader
            .fill_buf()
            .await
            .map_err(|error| Failure::new("worker_io", error.to_string()))?;
        if bytes.is_empty() {
            return Err(Failure::new("worker_exit", "Worker exited before reply"));
        }
        let end = bytes.iter().position(|ch| *ch == b'\n');
        let count = end.map_or(bytes.len(), |i| i + 1);
        if frame.len() + count > limit {
            return Err(Failure::new(
                "protocol",
                "Worker response exceeds frame limit",
            ));
        }
        frame.extend_from_slice(&bytes[..count]);
        reader.consume(count);
        if end.is_some() {
            return Ok(frame);
        }
    }
}

const WORKER_JOB_SLOTS: usize = 8;

#[derive(Clone)]
pub struct Worker {
    sender: mpsc::Sender<Job>,
    slots: Arc<Semaphore>,
    timeout: Option<Duration>,
    shutdown: watch::Sender<bool>,
    task: Arc<Mutex<Option<tokio::task::JoinHandle<()>>>>,
}
impl Worker {
    pub fn start() -> Result<Self, String> {
        let executable = env::var("RUST_COHORT_BIN").unwrap_or_else(|_| {
            format!(
                "rust/cohort-worker/target/release/tarkov-cohort-worker{}",
                env::consts::EXE_SUFFIX
            )
        });
        let args: Vec<String> = match env::var("RUST_COHORT_ARGS") {
            Ok(raw) => serde_json::from_str(&raw)
                .map_err(|_| "RUST_COHORT_ARGS must be a JSON string array")?,
            Err(_) => Vec::new(),
        };
        let timeout = env::var("RUST_API_COMPUTE_TIMEOUT_MS")
            .ok()
            .and_then(|v| v.parse::<u64>().ok())
            .filter(|v| *v > 0)
            .map(|v| Duration::from_millis(v.min(30_000)));
        let (sender, mut receiver) = mpsc::channel::<Job>(8);
        let (shutdown, mut stopped) = watch::channel(false);
        let task = tokio::spawn(async move {
            let mut session: Option<Session> = None;
            let mut next_id = 0;
            let mut pending = PendingJobs::default();
            loop {
                if pending.is_empty() {
                    let job = tokio::select! {biased;_ = stopped.changed()=>break,job=receiver.recv()=>match job{Some(job)=>job,None=>break}};
                    pending.push(job);
                }
                // Every queued item retains its original semaphore permit, so
                // moving them into the dispatcher cannot grow either FIFO.
                while let Ok(job) = receiver.try_recv() {
                    pending.push(job);
                }
                if *stopped.borrow() {
                    break;
                }
                let Some(job) = pending.pop(Instant::now()) else {
                    continue;
                };
                // The optional profile overview can stop waiting before
                // dispatch. Do not spend the shared worker on an unused read.
                if job.is_abandoned_snapshot() {
                    continue;
                }
                let dispatched = Instant::now();
                let queue_ms = (dispatched - job.queued).as_millis() as u64;
                let expired = dispatched >= job.deadline;
                let result = if expired {
                    Err(Failure::new(
                        "deadline",
                        "Cohort request timed out in queue",
                    ))
                } else {
                    next_id += 1;
                    let exchange = async {
                        if session.is_none() {
                            session = Some(Session::launch(&executable, &args)?)
                        }
                        session.as_mut().unwrap().exchange(next_id, &job.args).await
                    };
                    tokio::select! {biased;
                        _=stopped.changed()=>Err(Failure::new("stopped","Cohort worker stopped")),
                        result=timeout_at(job.deadline,exchange)=>match result{Ok(result)=>result,Err(_)=>Err(Failure::new("deadline","Cohort worker timed out"))},
                    }
                };
                let worker_ms = dispatched.elapsed().as_millis() as u64;
                // A job that expired in the queue has never touched the child;
                // do not destroy its healthy connection and warm page cache.
                if !expired
                    && result
                        .as_ref()
                        .is_err_and(|error| error.reason != "calculation_error")
                    && let Some(child) = session.take()
                {
                    child.stop().await;
                }
                crate::log_json(
                    &json!({"event":"cohort_job_v1","at":crate::now_ms(),"kind":Kind::from_job(&job.args).map(Kind::name),"backend":"rust","outcome":result.as_ref().map_or_else(|e|e.reason,|_|"success"),"elapsed_ms":job.queued.elapsed().as_millis()as u64,"queue_ms":queue_ms,"worker_ms":worker_ms}),
                );
                let _ = job.reply.send(result.map(|value| Computed {
                    value,
                    queue_ms,
                    worker_ms,
                }));
                if *stopped.borrow() {
                    break;
                }
            }
            if let Some(child) = session {
                child.stop().await;
            }
            while let Some(job) = pending.pop(Instant::now()) {
                let _ = job
                    .reply
                    .send(Err(Failure::new("stopped", "Cohort worker stopped")));
            }
            while let Ok(job) = receiver.try_recv() {
                let _ = job
                    .reply
                    .send(Err(Failure::new("stopped", "Cohort worker stopped")));
            }
        });
        Ok(Self {
            sender,
            slots: Arc::new(Semaphore::new(WORKER_JOB_SLOTS)),
            timeout,
            shutdown,
            task: Arc::new(Mutex::new(Some(task))),
        })
    }
    // A best-effort hint: callers must still bound the race with a real deadline.
    pub(crate) fn is_idle(&self) -> bool {
        self.slots.available_permits() == WORKER_JOB_SLOTS
    }
    pub async fn compute(&self, args: Value) -> Result<Computed, Failure> {
        self.compute_scheduled(args, QueueClass::Normal).await
    }

    pub(crate) async fn compute_scheduled(
        &self,
        args: Value,
        class: QueueClass,
    ) -> Result<Computed, Failure> {
        if matches!(
            Kind::from_job(&args),
            Some(Kind::AchievementBaseline | Kind::AchievementMetadata)
        ) {
            return Err(Failure::new(
                "protocol",
                "Asynchronous data jobs require a cache factory",
            ));
        }
        let permit = self
            .slots
            .clone()
            .try_acquire_owned()
            .map_err(|_| Failure::new("queue_full", "Cohort queue is full"))?;
        let queued = Instant::now();
        let default =
            Duration::from_millis(Kind::from_job(&args).map_or(15_000, Kind::deadline_ms));
        let budget = self.timeout.map_or(default, |limit| default.min(limit));
        let deadline = queued + budget;
        let (reply, answer) = oneshot::channel();
        self.sender
            .try_send(Job {
                args,
                class,
                queued,
                deadline,
                reply,
                _permit: permit,
            })
            .map_err(|_| Failure::new("queue_full", "Cohort queue unavailable"))?;
        timeout_at(deadline, answer)
            .await
            .map_err(|_| Failure::new("deadline", "Cohort request timed out"))?
            .map_err(|_| Failure::new("worker_exit", "Cohort worker unavailable"))?
    }
    pub async fn require_native_contract(&self) -> Result<(), Failure> {
        self.compute(json!({"kind":"native_worker_contract", "args":[1]}))
            .await?;
        Ok(())
    }

    pub fn shutdown(&self) {
        let _ = self.shutdown.send(true);
    }
    pub async fn stop(&self) {
        self.shutdown();
        if let Some(task) = self.task.lock().await.take() {
            let _ = task.await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_abandoned_stored_profiles_are_skipped() {
        let slots = Arc::new(Semaphore::new(2));
        let enqueue = |kind| {
            let (reply, answer) = oneshot::channel();
            let queued = Instant::now();
            let job = Job {
                args: json!({"kind":kind}),
                class: QueueClass::Interactive,
                queued,
                deadline: queued + Duration::from_secs(1),
                reply,
                _permit: slots.clone().try_acquire_owned().unwrap(),
            };
            (job, answer)
        };
        let (snapshot, answer) = enqueue("stored_pvp_snapshot_v2");
        assert!(!snapshot.is_abandoned_snapshot());
        drop(answer);
        assert!(snapshot.is_abandoned_snapshot());
        let (cohort, answer) = enqueue("arena");
        drop(answer);
        assert!(!cohort.is_abandoned_snapshot());
    }

    #[test]
    fn arena_batch_dispatch_is_bounded_fifo_and_not_starved() {
        let slots = Arc::new(Semaphore::new(WORKER_JOB_SLOTS));
        let queued = Instant::now();
        let mut pending = PendingJobs::default();
        for (id, class) in [
            (1, QueueClass::Normal),
            (2, QueueClass::Normal),
            (3, QueueClass::Interactive),
            (4, QueueClass::Interactive),
            (5, QueueClass::Interactive),
            (6, QueueClass::Interactive),
            (7, QueueClass::Normal),
            (8, QueueClass::Interactive),
        ] {
            let (reply, _answer) = oneshot::channel();
            pending.push(Job {
                args: json!(id),
                class,
                queued,
                deadline: queued + Duration::from_secs(5),
                reply,
                _permit: slots.clone().try_acquire_owned().unwrap(),
            });
        }
        assert!(slots.clone().try_acquire_owned().is_err());
        let mut order = Vec::new();
        while let Some(job) = pending.pop(queued) {
            order.push(job.args.as_u64().unwrap());
        }
        assert_eq!(order, [3, 4, 1, 5, 6, 2, 8, 7]);
        assert_eq!(slots.available_permits(), WORKER_JOB_SLOTS);
        assert!(pending.is_empty());
    }

    #[test]
    fn old_normal_work_is_not_overtaken_and_long_generic_jobs_stay_normal() {
        let slots = Arc::new(Semaphore::new(WORKER_JOB_SLOTS));
        let queued = Instant::now();
        let mut pending = PendingJobs::default();
        for (kind, class, age_ms, budget_ms) in [
            (
                "arena",
                QueueClass::Normal,
                0,
                Kind::ArenaCohort.deadline_ms(),
            ),
            (
                "persistent_average",
                QueueClass::Normal,
                100,
                Kind::PersistentAverage.deadline_ms(),
            ),
            (
                "arena",
                QueueClass::Interactive,
                200,
                Kind::ArenaCohort.deadline_ms(),
            ),
        ] {
            let (reply, _answer) = oneshot::channel();
            let at = queued + Duration::from_millis(age_ms);
            pending.push(Job {
                args: json!({"kind":kind}),
                class,
                queued: at,
                deadline: at + Duration::from_millis(budget_ms),
                reply,
                _permit: slots.clone().try_acquire_owned().unwrap(),
            });
        }
        let dispatch = queued + Duration::from_secs(2);
        let first = pending.pop(dispatch).unwrap();
        assert_eq!(first.args["kind"], "arena");
        assert!(first.class == QueueClass::Normal);
        let second = pending.pop(dispatch).unwrap();
        assert_eq!(second.args["kind"], "persistent_average");
        assert!(pending.pop(dispatch).unwrap().class == QueueClass::Interactive);
    }

    #[tokio::test]
    async fn reply_frames_are_bounded_and_preserve_following_frame() {
        let mut reader = BufReader::new(b"{\"id\":1}\nsecond\n".as_slice());
        assert_eq!(
            read_frame(&mut reader, RESPONSE_LIMIT).await.unwrap(),
            b"{\"id\":1}\n"
        );
        assert_eq!(
            read_frame(&mut reader, RESPONSE_LIMIT).await.unwrap(),
            b"second\n"
        );
    }
    #[tokio::test]
    async fn truncated_and_oversized_replies_fail_closed() {
        let mut reader = BufReader::new(b"unfinished".as_slice());
        assert_eq!(
            read_frame(&mut reader, RESPONSE_LIMIT)
                .await
                .unwrap_err()
                .reason,
            "worker_exit"
        );
        let data = vec![b'x'; RESPONSE_LIMIT + 1];
        let mut reader = BufReader::new(data.as_slice());
        assert_eq!(
            read_frame(&mut reader, RESPONSE_LIMIT)
                .await
                .unwrap_err()
                .reason,
            "protocol"
        );
    }
    #[tokio::test]
    async fn stored_profile_reply_uses_its_larger_bounded_frame() {
        let job = json!({"kind":"stored_pvp_snapshot_v2","args":[1]});
        let kind = Kind::from_job(&job).unwrap();
        let response = json!({"aid":1,"id":2,"mode":"regular","stats":{"sample":"x".repeat(RESPONSE_LIMIT)},
            "upstreamUpdatedAt":3,"capturedAt":4,"seriesId":1,"achievementIds":[]});
        let mut frame = serde_json::to_vec(&json!({"id":1,"result":response})).unwrap();
        frame.push(b'\n');
        assert!(frame.len() > RESPONSE_LIMIT);
        let mut small = BufReader::new(frame.as_slice());
        assert_eq!(
            read_frame(&mut small, Kind::Baseline.response_limit())
                .await
                .unwrap_err()
                .reason,
            "protocol"
        );
        let mut large = BufReader::new(frame.as_slice());
        let reply = read_frame(&mut large, kind.response_limit()).await.unwrap();
        let reply: Value = serde_json::from_slice(&reply).unwrap();
        assert!(kind.valid_worker(&reply["result"], &job));
        let oversized = vec![b'x'; kind.response_limit() + 1];
        let mut reader = BufReader::new(oversized.as_slice());
        assert_eq!(
            read_frame(&mut reader, kind.response_limit())
                .await
                .unwrap_err()
                .reason,
            "protocol"
        );
    }
    #[test]
    fn malformed_or_cross_identity_lookup_never_becomes_a_public_answer() {
        let input = json!({"aid":1,"cycleId":"s1"});
        let answer = json!({"available":true,"result":{"aid":1,"mode":"seasonal","cycleId":"s1","identity":{"aid":1,"mode":"seasonal","cycleId":"s1"}}});
        assert!(valid_lookup(&answer, &input));
        for result in [json!(false), json!("unexpected"), json!([])] {
            assert!(!valid_lookup(
                &json!({"available":true,"result":result}),
                &input
            ));
        }
        assert!(!valid_lookup(
            &json!({"available":"true","result":null}),
            &input
        ));
        for key in ["aid", "cycleId", "mode"] {
            let mut broken = answer.clone();
            broken["result"][key] = json!("wrong");
            assert!(!valid_lookup(&broken, &input));
            let mut broken = answer.clone();
            broken["result"]["identity"][key] = json!("wrong");
            assert!(!valid_lookup(&broken, &input));
        }
        assert!(valid_lookup(
            &json!({"available":true,"result":null}),
            &input
        ));
        assert!(valid_lookup(
            &json!({"available":false,"result":null}),
            &input
        ));
    }
}
