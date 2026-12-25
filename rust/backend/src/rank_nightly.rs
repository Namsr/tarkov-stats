//! Run all native ranking scopes under one outer host writer fence.
use crate::profile_nightly::phase;
use serde_json::{Value, json};
use std::{
    env,
    ffi::{OsStr, OsString},
    path::Path,
};
use tokio::sync::watch;

type Failure = Box<dyn std::error::Error>;
const MAX_MS: i64 = 3 * 60 * 60_000;

enum Scope {
    Single(&'static str),
    Arena(String),
}

impl Scope {
    fn name(&self) -> &str {
        match self {
            Self::Single(name) => name,
            Self::Arena(_) => "arena",
        }
    }
}

struct Job {
    scope: Scope,
    args: Vec<OsString>,
}

fn number(key: &'static str) -> Result<String, Failure> {
    let n: i64 = env::var(key)
        .ok()
        .and_then(|v| v.parse().ok())
        .filter(|n| (0..=9_007_199_254_740_991).contains(n))
        .ok_or(key)?;
    Ok(n.to_string())
}

fn jobs(paths: &[OsString; 3]) -> Result<Vec<Job>, Failure> {
    let [players, progression, target] = paths;
    let cutoff = number("TARKOVSTATS_NATIVE_RANK_ACTIVITY_CUTOFF_MS")?;
    let arena_cutoff = number("TARKOVSTATS_NATIVE_ARENA_RANK_CUTOFF_MS")?;
    let arena_minimum = number("TARKOVSTATS_NATIVE_ARENA_RANK_MIN_SAMPLE")?;
    let last_hero_minimum = number("TARKOVSTATS_NATIVE_ARENA_LAST_HERO_SAMPLE")?;
    let arena_cycle = env::var("TARKOVSTATS_NATIVE_ARENA_ARP_SEASON")?;
    let arp_season =
        crate::config::canonical_cycle(&arena_cycle).ok_or("invalid Arena ARP season")?;
    let confirmed = env::var("TARKOVSTATS_NATIVE_ARENA_ARP_CONFIRMED")?;
    if !matches!(confirmed.as_str(), "true" | "false") {
        return Err("explicit Arena ARP confirmation required".into());
    }
    let mut jobs = Vec::new();
    for (scope, key) in [
        ("regular", "TARKOVSTATS_NATIVE_REGULAR_RANK_MIN_SAMPLE"),
        ("pve", "TARKOVSTATS_NATIVE_PVE_RANK_MIN_SAMPLE"),
    ] {
        jobs.push(Job {
            scope: Scope::Single(scope),
            args: vec![
                "refresh-leaderboard-standard".into(),
                scope.into(),
                players.clone(),
                target.clone(),
                cutoff.clone().into(),
                number(key)?.into(),
            ],
        });
    }
    jobs.push(Job {
        scope: Scope::Arena(arp_season.clone()),
        args: vec![
            "refresh-leaderboard-arena".into(),
            players.clone(),
            target.clone(),
            arena_cutoff.into(),
            arena_minimum.into(),
            last_hero_minimum.into(),
            arp_season.into(),
            confirmed.into(),
        ],
    });
    let config = crate::config::Config::from_env();
    let seasonal_enabled = env::var("SEASONAL_ENABLED").as_deref() == Ok("true");
    match (
        env::var("TARKOVSTATS_NATIVE_SEASONAL_RANK_POLICY")?.as_str(),
        config.leaderboard_cycle(),
    ) {
        ("enabled", Some(cycle)) => {
            let cycle = crate::config::canonical_cycle(&env::var("SEASONAL_CYCLE_ID")?)
                .filter(|value| value.as_str() == cycle)
                .ok_or("invalid explicit Seasonal rank cycle")?;
            jobs.push(Job {
                scope: Scope::Single("seasonal"),
                args: vec![
                    "refresh-leaderboard-seasonal".into(),
                    cycle.into(),
                    progression.clone(),
                    players.clone(),
                    target.clone(),
                    cutoff.into(),
                    number("TARKOVSTATS_NATIVE_SEASONAL_RANK_MIN_SAMPLE")?.into(),
                ],
            });
        }
        ("disabled", None) if !seasonal_enabled => {}
        _ => {
            return Err("explicit Seasonal rank policy does not match the configured cycle".into());
        }
    }
    Ok(jobs)
}

fn committed_pointer(report: &Value) -> bool {
    // An incremental ranking refresh can keep the generation ID. The
    // publication timestamp is part of the persisted pointer, not a phase time.
    ["generation", "generatedAt"].iter().all(|key| {
        report[*key]
            .as_i64()
            .is_some_and(|value| (1..=9_007_199_254_740_991).contains(&value))
    })
}
fn published(scope: &Scope, report: &Value) -> bool {
    let Scope::Arena(season) = scope else {
        return committed_pointer(report);
    };
    report["scopes"].as_array().is_some_and(|rows| {
        let distinct = rows
            .iter()
            .filter_map(|row| row["scope"].as_str())
            .collect::<std::collections::BTreeSet<_>>();
        rows.len() == 10
            && crate::leaderboard::arena_rank_scopes(season)
                .all(|key| distinct.contains(key.as_str()))
            && rows.iter().all(committed_pointer)
    })
}

#[test]
fn rank_report_requires_both_parts_of_each_committed_pointer() {
    let pointer = json!({"generation":123,"generatedAt":456});
    assert!(published(&Scope::Single("regular"), &pointer));
    for malformed in [
        json!({"generation":123}),
        json!({"generatedAt":456}),
        json!({"generation":123,"generatedAt":0}),
        json!({"generation":123,"generatedAt":"456"}),
    ] {
        assert!(!published(&Scope::Single("seasonal"), &malformed));
    }
    let scope = Scope::Arena("live".into());
    let mut arena = json!({"scopes":crate::leaderboard::arena_rank_scopes("live")
        .map(|key| json!({"scope":key,"generation":123,"generatedAt":456}))
        .collect::<Vec<_>>()});
    assert!(published(&scope, &arena));
    assert!(!published(&Scope::Arena("retired".into()), &arena));
    arena["scopes"][9]["generatedAt"] = Value::Null;
    assert!(!published(&scope, &arena));
}

async fn publish(
    bin: &Path,
    jobs: Vec<Job>,
    deadline: i64,
    stop: watch::Receiver<bool>,
) -> (Value, i32) {
    let mut results = Vec::new();
    let mut failed = false;
    for job in jobs {
        let args: Vec<&OsStr> = job.args.iter().map(OsString::as_os_str).collect();
        let outcome = phase(bin, &args, deadline, &[], stop.clone()).await;
        let (status, report) = match outcome {
            Ok(result) if result.stopped || result.timed_out => {
                let (status, code) = if result.stopped {
                    ("signal", 143)
                } else {
                    ("deadline", 75)
                };
                results
                    .push(json!({"scope":job.scope.name(),"status":status,"report":result.report}));
                return (json!({"ok":false,"reason":status,"scopes":results}), code);
            }
            Ok(result) if result.success() && published(&job.scope, &result.report) => {
                ("published", result.report)
            }
            Ok(result) => {
                failed = true;
                ("failed", result.report)
            }
            Err(_) => {
                failed = true;
                ("failed", Value::Null)
            }
        };
        results.push(json!({"scope":job.scope.name(),"status":status,"report":report}));
    }
    (
        json!({"ok":!failed,"reason":if failed{"partial_failure"}else{"complete"},"scopes":results}),
        if failed { 1 } else { 0 },
    )
}

pub(crate) fn run() -> i32 {
    let Ok(paths) = env::args_os().skip(2).collect::<Vec<_>>().try_into() else {
        eprintln!("usage: tarkov-backend run-native-ranks PLAYERS PROGRESSION LEADERBOARDS");
        return 2;
    };
    let tasks = match jobs(&paths) {
        Ok(tasks) => tasks,
        Err(_) => {
            eprintln!("native ranks require an explicit valid publication policy");
            return 2;
        }
    };
    let result = (|| -> Result<(Value, i32), Failure> {
        let limit = crate::now_ms().saturating_add(MAX_MS);
        let deadline = crate::pve_queue::numeric(
            "NATIVE_RANK_DEADLINE_MS",
            limit,
            1,
            9_007_199_254_740_991i64,
        )?
        .min(limit);
        let bin = env::current_exe()?;
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        Ok(rt.block_on(async {
            let (send, stop) = watch::channel(false);
            let task = tokio::spawn(async move {
                crate::shutdown_signal().await;
                let _ = send.send(true);
                std::future::pending::<()>().await;
            });
            let receipt = publish(&bin, tasks, deadline, stop).await;
            task.abort();
            receipt
        }))
    })();
    match result {
        Ok((receipt, code)) => {
            crate::log_json(&receipt);
            code
        }
        Err(_) => {
            eprintln!("native ranks runner failed");
            1
        }
    }
}
