//! Detached native replacement for the three-phase publication job.
use crate::profile_nightly::phase;
use serde_json::{Value, json};
use std::{env, ffi::OsStr, path::Path};
use tokio::sync::watch;
type Failure = Box<dyn std::error::Error>;
const RUN_WINDOW_MS: i64 = 3 * 60 * 60_000;

#[derive(Clone, Copy)]
enum Kind {
    Averages,
    Progression,
    Tempo,
}
impl Kind {
    fn name(self) -> &'static str {
        match self {
            Self::Averages => "averages",
            Self::Progression => "progression",
            Self::Tempo => "achievementTempo",
        }
    }
    fn valid(self, report: &Value) -> bool {
        match self {
            Self::Averages | Self::Progression => report["scopes"].is_array(),
            Self::Tempo => {
                report["event"] == "achievement_tempo_publication"
                    && report["errors"].as_array().is_some_and(Vec::is_empty)
            }
        }
    }
}
async fn publish(
    bin: &Path,
    paths: &[&OsStr; 5],
    deadline: i64,
    stop: watch::Receiver<bool>,
) -> Result<(Value, i32), Failure> {
    let [players, progression, averages, tempo, worker] = paths;
    let mut reports = Vec::new();
    let mut failed = false;
    let mut deferred = false;
    for kind in [Kind::Averages, Kind::Progression, Kind::Tempo] {
        let no_vars = [];
        let tempo_vars = [
            (OsStr::new("PROGRESSION_SQLITE_PATH"), *progression),
            (OsStr::new("ACHIEVEMENT_TEMPO_SQLITE_PATH"), *tempo),
        ];
        let args = match kind {
            Kind::Averages => vec![
                OsStr::new("materialize-average-due"),
                players,
                progression,
                averages,
                worker,
            ],
            Kind::Progression => vec![OsStr::new("materialize-progression-due"), progression],
            Kind::Tempo => vec![OsStr::new("materialize-achievement-tempo")],
        };
        let vars = if matches!(kind, Kind::Tempo) {
            tempo_vars.as_slice()
        } else {
            no_vars.as_slice()
        };
        let result = phase(bin, &args, deadline, vars, stop.clone()).await;
        let (status, report) = match result {
            Ok(result) if result.stopped => {
                reports
                    .push(json!({"phase":kind.name(),"status":"stopped","report":result.report}));
                return Ok((json!({"ok":false,"reason":"signal","phases":reports}), 143));
            }
            Ok(result) if result.timed_out => {
                reports
                    .push(json!({"phase":kind.name(),"status":"deadline","report":result.report}));
                return Ok((json!({"ok":false,"reason":"deadline","phases":reports}), 75));
            }
            Ok(result) if result.success() && kind.valid(&result.report) => {
                ("completed", result.report)
            }
            Ok(result) if result.code == Some(75) && result.report["scopes"].is_array() => {
                deferred = true;
                ("deferred", result.report)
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
        reports.push(json!({"phase":kind.name(),"status":status,"report":report}));
    }
    let code = if failed {
        1
    } else if deferred {
        75
    } else {
        0
    };
    Ok((
        json!({"ok":code==0,"reason":if failed{"partial_failure"}else if deferred{"deferred"}else{"complete"},"phases":reports}),
        code,
    ))
}
fn validate_paths(paths: [&Path; 4]) -> Result<(), Failure> {
    let mut resolved = std::collections::HashSet::new();
    #[cfg(unix)]
    let mut identities = std::collections::HashSet::new();
    for (index, path) in paths.into_iter().enumerate() {
        let canonical = if let Ok(metadata) = path.metadata() {
            if !metadata.is_file() {
                return Err("publication database must be a regular file".into());
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt;
                if !identities.insert((metadata.dev(), metadata.ino())) {
                    return Err("publication database paths must be distinct".into());
                }
            }
            path.canonicalize()?
        } else {
            if index < 2 || path.symlink_metadata().is_ok() {
                return Err(
                    "publication requires existing source databases and valid output paths".into(),
                );
            }
            let parent = path
                .parent()
                .filter(|v| !v.as_os_str().is_empty())
                .unwrap_or_else(|| Path::new("."));
            parent
                .canonicalize()?
                .join(path.file_name().ok_or("invalid publication output")?)
        };
        if !resolved.insert(canonical) {
            return Err("publication database paths must be distinct".into());
        }
    }
    Ok(())
}
pub(crate) fn run() -> i32 {
    let args: Vec<_> = env::args_os().skip(2).collect();
    let [players, progression, averages, tempo, worker] = args.as_slice() else {
        eprintln!(
            "usage: tarkov-backend run-native-publications PLAYERS PROGRESSION AVERAGES TEMPO RUST_WORKER"
        );
        return 2;
    };
    let result = (|| -> Result<(Value, i32), Failure> {
        validate_paths([players, progression, averages, tempo].map(Path::new))?;
        let limit = crate::now_ms().saturating_add(RUN_WINDOW_MS);
        let deadline = crate::pve_queue::numeric(
            "PUBLICATION_DEADLINE_MS",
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
            let result = publish(
                &bin,
                &[players, progression, averages, tempo, worker],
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
            eprintln!("native publications job failed: {error}");
            1
        }
    }
}
