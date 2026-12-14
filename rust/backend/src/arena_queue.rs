use crate::{
    arena_capture::{self, Job},
    arena_normalized_writer::LeaseLost,
    arena_wire::PARSER_VERSION,
    now_ms, pve_feed,
    pve_queue::{numeric, stop},
    tracked_pve_http::Source,
};
use rusqlite::{Connection, OpenFlags, OptionalExtension, TransactionBehavior, params};
use serde::Serialize;
use std::{env, error::Error, path::PathBuf, sync::Arc, time::Duration};
use tokio::{
    sync::Mutex,
    task::JoinSet,
    time::{self, Instant, MissedTickBehavior},
};
type AnyResult<T> = Result<T, Box<dyn Error>>;
const DAY: i64 = 86_400_000;

pub(crate) struct Settings {
    path: PathBuf,
    spacing: Duration,
    concurrency: usize,
    pub(crate) attempts: usize,
    pub(crate) timeout: Duration,
    pub(crate) budget: Duration,
    lease_ms: i64,
    busy_timeout: Duration,
    max_completed: usize,
}
impl Settings {
    pub(crate) fn load(path: PathBuf) -> AnyResult<Self> {
        let run_ms = numeric(
            "ARENA_PROFILE_SYNC_MAX_RUN_MS",
            1_500_000u64,
            60_000,
            43_200_000,
        )?;
        let budget = if let Some(value) = env::var("PROFILE_QUEUE_DEADLINE_MS")
            .ok()
            .filter(|v| !v.is_empty())
        {
            let at = value.parse::<i64>()?;
            if !(1..=9_007_199_254_740_991).contains(&at) {
                return Err("invalid PROFILE_QUEUE_DEADLINE_MS".into());
            }
            run_ms.min(at.saturating_sub(now_ms()).max(0) as u64)
        } else {
            run_ms
        };
        Ok(Self {
            path,
            spacing: Duration::from_secs_f64(
                1.0 / numeric("ARENA_PROFILE_SYNC_RPS", 2.0f64, 0.1, 20.0)?,
            ),
            concurrency: numeric("ARENA_PROFILE_SYNC_CONCURRENCY", 2usize, 1, 20)?,
            attempts: numeric("ARENA_PROFILE_SYNC_MAX_RETRIES", 3usize, 0, 10)? + 1,
            timeout: Duration::from_millis(numeric(
                "ARENA_PROFILE_SYNC_TIMEOUT_MS",
                30_000u64,
                1_000,
                300_000,
            )?),
            budget: Duration::from_millis(budget),
            lease_ms: numeric("ARENA_PROFILE_SYNC_LEASE_MS", 1_800_000i64, 60_000, DAY)?,
            busy_timeout: Duration::from_millis(numeric(
                "ARENA_PROFILE_SYNC_DB_BUSY_TIMEOUT_MS",
                30_000u64,
                10,
                300_000,
            )?),
            max_completed: numeric(
                "ARENA_PROFILE_SYNC_MAX_COMPLETED",
                usize::MAX,
                1,
                usize::MAX,
            )?,
        })
    }
}
#[derive(Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Summary {
    attempted: usize,
    completed: usize,
    not_found: usize,
    stale: usize,
    errors: usize,
    superseded: usize,
    stop_reason: Option<&'static str>,
    duration_ms: u128,
}
#[derive(Clone, Copy)]
struct Work {
    aid: i64,
    version: i64,
}
pub(crate) struct Lease {
    pub(crate) db: Connection,
    pub(crate) owner: String,
    pub(crate) age: i64,
}
impl Lease {
    pub(crate) fn take(config: &Settings) -> AnyResult<Self> {
        let db = Connection::open_with_flags(
            &config.path,
            OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        db.busy_timeout(config.busy_timeout)?;
        db.prepare("SELECT aid,feed_updated_at,schema_version,last_run_id FROM arena_profile_sync_queue LIMIT 0")?;
        db.prepare(
            "SELECT aid,arena_mode,parser_version,upstream_version FROM arena_mode_stats LIMIT 0",
        )?;
        db.prepare("SELECT aid FROM excluded_players LIMIT 0")?;
        db.execute_batch("CREATE TABLE IF NOT EXISTS arena_profile_sync_lease(id INTEGER PRIMARY KEY CHECK(id=1),owner TEXT NOT NULL,heartbeat_at INTEGER NOT NULL)")?;
        let owner = match env::var("ARENA_PROFILE_SYNC_RUN_ID")
            .ok()
            .filter(|v| !v.is_empty())
        {
            Some(owner) if owner.len() <= 128 => owner,
            Some(_) => return Err("invalid Arena run ID".into()),
            None => pve_feed::token()?,
        };
        let now = now_ms();
        if db.execute(
            "INSERT INTO arena_profile_sync_lease VALUES(1,?1,?2)
            ON CONFLICT(id) DO UPDATE SET owner=excluded.owner,heartbeat_at=excluded.heartbeat_at
            WHERE heartbeat_at<?3",
            params![owner, now, now - config.lease_ms],
        )? != 1
        {
            return Err("another Arena profile sync is active".into());
        }
        let lease = Self {
            db,
            owner,
            age: config.lease_ms,
        };
        lease.db.execute_batch("
CREATE INDEX IF NOT EXISTS idx_arena_profile_sync_queue_fresh ON arena_profile_sync_queue(feed_updated_at DESC,aid) WHERE status='pending';
CREATE INDEX IF NOT EXISTS idx_arena_profile_sync_queue_debt ON arena_profile_sync_queue(updated_at,aid) WHERE status IN ('pending','error');")?;
        Ok(lease)
    }
    pub(crate) fn heartbeat(&self) -> AnyResult<()> {
        let now = now_ms();
        if self.db.execute(
            "UPDATE arena_profile_sync_lease SET heartbeat_at=?1 WHERE id=1 AND owner=?2
            AND heartbeat_at BETWEEN ?3 AND ?1",
            params![now, self.owner, now - self.age],
        )? != 1
        {
            return Err(LeaseLost.into());
        }
        Ok(())
    }
    fn claim(&mut self, attempted: usize) -> AnyResult<Option<Work>> {
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let now = now_ms();
        let valid: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM arena_profile_sync_lease WHERE id=1
           AND owner=?1 AND heartbeat_at BETWEEN ?2 AND ?3)",
            params![self.owner, now - self.age, now],
            |r| r.get(0),
        )?;
        if !valid {
            return Err(LeaseLost.into());
        }
        let lanes = if attempted % 5 == 4 {
            [true, false]
        } else {
            [false, true]
        };
        for debt in lanes {
            let (index, filter, order) = if debt {
                (
                    "debt",
                    "NOT(q.status='pending' AND q.feed_updated_at>=?3)",
                    "q.updated_at,q.aid",
                )
            } else {
                (
                    "fresh",
                    "q.status='pending' AND q.feed_updated_at>=?3",
                    "q.feed_updated_at DESC,q.aid",
                )
            };
            let sql=format!("SELECT q.aid,q.feed_updated_at FROM arena_profile_sync_queue q
                INDEXED BY idx_arena_profile_sync_queue_{index}
                WHERE q.status IN ('pending','error') AND q.schema_version=?1
                AND COALESCE(q.last_run_id,'')<>?2 AND {filter}
                AND NOT EXISTS(SELECT 1 FROM excluded_players e WHERE e.aid=q.aid)
                AND NOT EXISTS(SELECT 1 FROM arena_mode_stats p WHERE p.aid=q.aid GROUP BY p.aid
                    HAVING COUNT(DISTINCT p.arena_mode)=6 AND SUM(p.arena_mode='overall')=1
                      AND MIN(p.upstream_version)>=q.feed_updated_at AND MIN(p.parser_version)>=q.schema_version)
                ORDER BY {order} LIMIT 1");
            let work = tx
                .query_row(&sql, params![PARSER_VERSION, self.owner, now - DAY], |r| {
                    Ok(Work {
                        aid: r.get(0)?,
                        version: r.get(1)?,
                    })
                })
                .optional()?;
            if let Some(work) = work {
                tx.execute(
                    "UPDATE arena_profile_sync_queue SET last_run_id=?1,updated_at=?2
                    WHERE aid=?3 AND feed_updated_at=?4 AND schema_version=?5",
                    params![self.owner, now, work.aid, work.version, PARSER_VERSION],
                )?;
                tx.commit()?;
                return Ok(Some(work));
            }
        }
        tx.commit()?;
        Ok(None)
    }
    fn save(&self, work: Work, attempts: usize, result: Outcome) -> AnyResult<bool> {
        let now = now_ms();
        let changes=self.db.execute("UPDATE arena_profile_sync_queue SET status=?1,attempts=attempts+?2,
            http_status=?3,error=?4,updated_at=?5 WHERE aid=?6 AND feed_updated_at=?7 AND schema_version=?8 AND last_run_id=?9
            AND status IN ('pending','error') AND NOT EXISTS(SELECT 1 FROM excluded_players e WHERE e.aid=?6)
            AND EXISTS (SELECT 1 FROM arena_profile_sync_lease WHERE id=1 AND owner=?9 AND heartbeat_at BETWEEN ?10 AND ?5)",
            params![result.status,attempts as i64,result.http,result.message,now,work.aid,work.version,PARSER_VERSION,self.owner,now-self.age])?;
        if changes == 0 {
            self.heartbeat()?;
        }
        Ok(changes > 0)
    }
}
impl Drop for Lease {
    fn drop(&mut self) {
        let _ = self.db.execute(
            "DELETE FROM arena_profile_sync_lease WHERE id=1 AND owner=?1",
            [&self.owner],
        );
    }
}
#[derive(Clone, Copy)]
struct Outcome {
    status: &'static str,
    http: i64,
    message: Option<&'static str>,
}
impl Outcome {
    fn new(status: &'static str, http: i64) -> Self {
        Self {
            status,
            http,
            message: None,
        }
    }
    fn retry(message: &'static str) -> Self {
        Self {
            status: "error",
            http: 503,
            message: Some(message),
        }
    }
}
enum ResultKind {
    Finished(Work, usize, Outcome),
    Cut,
    LostLease,
}
struct Workers {
    config: Settings,
    source: Source,
    owner: String,
    until: Instant,
    next: Mutex<Instant>,
}
impl Workers {
    async fn reserve(&self) -> Instant {
        let mut next = self.next.lock().await;
        let at = Instant::now().max(*next);
        *next = at + self.config.spacing;
        at
    }
    async fn attempt(&self, work: Work, first: Instant) -> ResultKind {
        for attempt in 1..=self.config.attempts {
            let at = if attempt == 1 {
                first
            } else {
                self.reserve().await
            };
            if at >= self.until {
                return ResultKind::Cut;
            }
            time::sleep_until(at).await;
            let remaining = self.until.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return ResultKind::Cut;
            }
            let job = Job {
                db: self.config.path.clone(),
                aid: work.aid,
                expected: work.version,
                at: now_ms(),
                lease: Some(self.owner.clone()),
            };
            // Drop domain errors before an await; only the safe terminal
            // classification is kept for the queue.
            let (outcome, retry) = match time::timeout(
                remaining.min(self.config.timeout),
                arena_capture::with_network(&job, &self.source),
            )
            .await
            {
                Err(_) => (Outcome::retry("Arena profile source timed out"), true),
                Ok(Err(error)) if error.is::<LeaseLost>() => return ResultKind::LostLease,
                Ok(Err(_)) => (Outcome::retry("Arena profile capture failed"), true),
                Ok(Ok(reply)) => match reply["state"].as_str() {
                    Some("not_found") => (Outcome::new("not_found", 404), false),
                    Some("stale") if reply.get("actualUpdatedAt").is_some() => {
                        (Outcome::new("stale", 409), false)
                    }
                    Some("updated" | "stale")
                        if reply["profileUpdatedAt"]
                            .as_i64()
                            .is_some_and(|v| v >= work.version)
                            && reply["schemaVersion"].as_i64() == Some(PARSER_VERSION) =>
                    {
                        (Outcome::new("completed", 200), false)
                    }
                    Some("population_limit" | "excluded") => {
                        (Outcome::retry("Arena profile was not written"), false)
                    }
                    _ => (
                        Outcome::retry("Arena capture returned an incomplete version"),
                        true,
                    ),
                },
            };
            if !retry || attempt == self.config.attempts {
                if Instant::now() >= self.until && retry {
                    return ResultKind::Cut;
                }
                return ResultKind::Finished(work, attempt, outcome);
            }
            let at = Instant::now() + Duration::from_millis((1000u64 << (attempt - 1)).min(30_000));
            if at >= self.until {
                return ResultKind::Cut;
            }
            time::sleep_until(at).await;
        }
        unreachable!("Arena attempts is nonzero")
    }
}
async fn drain(config: Settings) -> AnyResult<Summary> {
    let started = Instant::now();
    let until = started + config.budget;
    if config.budget.is_zero() {
        return Ok(Summary {
            stop_reason: Some("max_run_ms"),
            ..Summary::default()
        });
    }
    let mut lease = Lease::take(&config)?;
    drain_held(config, &mut lease, until).await
}
pub(crate) async fn drain_held(
    config: Settings,
    lease: &mut Lease,
    until: Instant,
) -> AnyResult<Summary> {
    let started = Instant::now();
    let mut report = Summary::default();
    if started >= until {
        report.stop_reason = Some("max_run_ms");
        return Ok(report);
    }
    lease.heartbeat()?;
    let source = Source::connect().ok_or("Arena public source unavailable")?;
    let mut heartbeat = time::interval(Duration::from_millis(
        (config.lease_ms / 4).clamp(1000, 30_000) as u64,
    ));
    heartbeat.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let worker = Arc::new(Workers {
        owner: lease.owner.clone(),
        config,
        source,
        until,
        next: Mutex::new(started),
    });
    let mut running = JoinSet::new();
    let stop = stop();
    tokio::pin!(stop);
    loop {
        if Instant::now() >= until {
            report.stop_reason = Some("max_run_ms");
            break;
        }
        if report.completed >= worker.config.max_completed {
            report.stop_reason = Some("max_completed");
            break;
        }
        while running.len() < worker.config.concurrency
            && report.completed.saturating_add(running.len()) < worker.config.max_completed
        {
            let Some(work) = lease.claim(report.attempted)? else {
                break;
            };
            report.attempted += 1;
            let first = worker.reserve().await;
            let shared = worker.clone();
            running.spawn(async move { shared.attempt(work, first).await });
        }
        if running.is_empty() {
            report.stop_reason = Some("queue_exhausted");
            break;
        }
        tokio::select! {
            biased;
            _ = &mut stop => {report.stop_reason=Some("signal");break;},
            _ = time::sleep_until(until) => {report.stop_reason=Some("max_run_ms");break;},
            joined=running.join_next()=>match joined.transpose()?.expect("Arena workers are active") {
                ResultKind::LostLease=>return Err(LeaseLost.into()),
                ResultKind::Cut=>{report.stop_reason=Some("max_run_ms");break;},
                ResultKind::Finished(work,attempts,result)=>{
                    if !lease.save(work,attempts,result)? {report.superseded+=1;}
                    else {
                        match result.status {
                            "completed"=>report.completed+=1,"not_found"=>report.not_found+=1,
                            "stale"=>report.stale+=1,_=>report.errors+=1,
                        }
                    }
                }
            },
            _ = heartbeat.tick()=>lease.heartbeat()?,
        }
    }
    running.abort_all();
    while running.join_next().await.is_some() {}
    report.duration_ms = started.elapsed().as_millis();
    Ok(report)
}
pub(crate) fn run() -> i32 {
    let args: Vec<_> = env::args_os().skip(2).collect();
    let [path] = args.as_slice() else {
        eprintln!("usage: tarkov-backend drain-arena-profile-queue PLAYERS");
        return 2;
    };
    let result = Settings::load(path.into()).and_then(|config| {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()?
            .block_on(drain(config))
    });
    match result {
        Ok(summary) => {
            crate::log_json(
                &serde_json::to_value(summary).expect("serializable Arena queue summary"),
            );
            0
        }
        Err(error) => {
            eprintln!("Arena profile queue failed: {error}");
            if error
                .downcast_ref::<rusqlite::Error>()
                .and_then(rusqlite::Error::sqlite_error_code)
                .is_some_and(|c| {
                    matches!(
                        c,
                        rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked
                    )
                })
            {
                75
            } else {
                1
            }
        }
    }
}
