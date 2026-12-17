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
    Baselines,
    Progression,
    Tempo,
}
impl Kind {
    fn name(self) -> &'static str {
        match self {
            Self::Averages => "averages",
            Self::Baselines => "achievementBaselines",
            Self::Progression => "progression",
            Self::Tempo => "achievementTempo",
        }
    }
    fn valid(self, report: &Value) -> bool {
        match self {
            Self::Averages | Self::Progression => report["scopes"].is_array(),
            Self::Baselines => valid_baselines(report),
            Self::Tempo => {
                report["event"] == "achievement_tempo_publication"
                    && report["errors"].as_array().is_some_and(Vec::is_empty)
            }
        }
    }
}
fn valid_baselines(report: &Value) -> bool {
    let backfill = &report["regularRiskBackfill"];
    let (Some(updated), Some(candidates)) = (
        backfill["updated"].as_u64(),
        backfill["candidates"].as_u64(),
    ) else {
        return false;
    };
    // Both source databases are mandatory in this role. A standalone
    // not_available backfill or a missing/duplicate mode is not a clean pass.
    let Some(modes) = report["modes"].as_array() else {
        return false;
    };
    if updated > candidates || backfill.get("status").is_some() || modes.len() != 2 {
        return false;
    }
    modes.iter().zip(["regular", "pve"]).all(|(row, mode)| {
        if row["mode"] != mode {
            return false;
        }
        if row["status"] == "skipped" {
            return row.get("publication").is_none();
        }
        let publication = &row["publication"];
        publication["mode"] == mode
            && publication["generatedAt"].as_u64().is_some_and(|at| at > 0)
            && publication["total"].is_u64()
            && match row["status"].as_str() {
                Some("published") => {
                    publication["generation"].as_u64().is_some_and(|n| n > 0)
                        && publication["achievements"].is_u64()
                }
                Some("owners_rebuilt") => mode == "regular" && publication["owners"].is_u64(),
                _ => false,
            }
    })
}
#[test]
fn baseline_success_requires_both_modes_and_a_completed_backfill() {
    let skipped = json!({
        "modes":[{"mode":"regular","status":"skipped"},{"mode":"pve","status":"skipped"}],
        "regularRiskBackfill":{"updated":0,"candidates":0}
    });
    assert!(Kind::Baselines.valid(&skipped));
    for (field, value) in [
        ("regularRiskBackfill", json!({"status":"not_available"})),
        (
            "regularRiskBackfill",
            json!({"status":"failed","updated":0,"candidates":0}),
        ),
        ("regularRiskBackfill", json!({"updated":2,"candidates":1})),
        ("modes", json!([skipped["modes"][0]])),
        ("modes", json!([skipped["modes"][0], skipped["modes"][0]])),
    ] {
        let mut malformed = skipped.clone();
        malformed[field] = value;
        assert!(!Kind::Baselines.valid(&malformed));
    }
    for status in ["failed", "owners_rebuilt", "published", "unknown"] {
        let mut malformed = skipped.clone();
        malformed["modes"][1]["status"] = json!(status);
        assert!(!Kind::Baselines.valid(&malformed));
    }
}
async fn publish(
    bin: &Path,
    paths: &[&OsStr; 4],
    tempo: Option<&OsStr>,
    deadline: i64,
    stop: watch::Receiver<bool>,
) -> Result<(Value, i32), Failure> {
    let [players, progression, averages, worker] = paths;
    let mut reports = Vec::new();
    let mut failed = false;
    let mut deferred = false;
    let tempo_vars = tempo.map(|tempo| {
        [
            (OsStr::new("PROGRESSION_SQLITE_PATH"), *progression),
            (OsStr::new("ACHIEVEMENT_TEMPO_SQLITE_PATH"), tempo),
        ]
    });
    // Only the pinned no-Tempo role takes ownership of the baseline pass
    // formerly embedded in the legacy progression startup.
    let phases = if tempo.is_none() {
        [Kind::Averages, Kind::Baselines, Kind::Progression]
    } else {
        [Kind::Averages, Kind::Progression, Kind::Tempo]
    };
    for kind in phases {
        let args = match kind {
            Kind::Averages => vec![
                OsStr::new("materialize-average-due"),
                players,
                progression,
                averages,
                worker,
            ],
            Kind::Baselines => vec![
                OsStr::new("materialize-achievement-baselines-due"),
                players,
                progression,
                worker,
            ],
            Kind::Progression => vec![OsStr::new("materialize-progression-due"), progression],
            Kind::Tempo => vec![OsStr::new("materialize-achievement-tempo")],
        };
        let vars = match (kind, tempo_vars.as_ref()) {
            (Kind::Tempo, Some(vars)) => vars.as_slice(),
            _ => &[],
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
            Ok(result)
                if !matches!(kind, Kind::Baselines)
                    && result.code == Some(75)
                    && result.report["scopes"].is_array() =>
            {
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
fn validate_paths<'a>(paths: impl IntoIterator<Item = &'a Path>) -> Result<(), Failure> {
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
    let (players, progression, averages, tempo, worker) = match args.as_slice() {
        [role, players, progression, averages, worker] if role == "--without-tempo" => {
            (players, progression, averages, None, worker)
        }
        [players, progression, averages, tempo, worker] => (
            players,
            progression,
            averages,
            Some(tempo.as_os_str()),
            worker,
        ),
        _ => {
            eprintln!(
                "usage: tarkov-backend run-native-publications PLAYERS PROGRESSION AVERAGES TEMPO WORKER\n       tarkov-backend run-native-publications --without-tempo PLAYERS PROGRESSION AVERAGES WORKER"
            );
            return 2;
        }
    };
    let result = (|| -> Result<(Value, i32), Failure> {
        validate_paths(
            [players, progression, averages]
                .map(Path::new)
                .into_iter()
                .chain(tempo.map(Path::new)),
        )?;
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
                &[players, progression, averages, worker],
                tempo,
                deadline,
                stop,
            )
            .await;
            task.abort();
            result
        })
    })();
    match result {
        Ok((mut summary, code)) => {
            if tempo.is_none() {
                summary["omitted"] = json!(["achievementTempo"]);
            }
            crate::log_json(&summary);
            code
        }
        Err(error) => {
            eprintln!("native publications job failed: {error}");
            1
        }
    }
}
