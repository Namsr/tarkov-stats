use super::{Failure, MAX_AID, Mode, cycle_id};
use crate::{
    arena_capture, now_ms, seasonal_capture, seasonal_lifecycle,
    seasonal_operator::Cycle,
    snapshot_normalization::Mode as Persistent,
    tarkov_profile_parser, tarkov_xp_reference,
    tracked_profile_sync::{self, Profile},
    tracked_pve_http::Source,
};
use serde_json::{Value, json};
use std::{env, path::Path};

fn result(value: &Value) -> Value {
    if value.get("actualUpdatedAt").is_some() || value["state"] == "stale" {
        return json!({"outcome":"retryable","state":"stale","actualUpdatedAt":value["actualUpdatedAt"]});
    }
    let state = value["state"].as_str().unwrap_or("updated");
    let outcome = match state {
        "not_found" | "skipped_before_cutoff" => "skipped",
        _ => "completed",
    };
    json!({"outcome":outcome,"state":state,"profileUpdatedAt":value["profileUpdatedAt"]})
}

pub(super) async fn capture(
    source: &Source,
    players: &Path,
    progression: &Path,
    mode: Mode,
    cycle: Option<&str>,
    aid: i64,
    expected: i64,
) -> Result<Value, Failure> {
    if mode == Mode::Arena {
        let job = arena_capture::Job {
            db: players.into(),
            aid,
            expected,
            at: now_ms(),
            lease: None,
        };
        let response = arena_capture::with_network(&job, source).await?;
        return Ok(result(&response));
    }
    if mode == Mode::Seasonal {
        let Some(cycle) = Cycle::settings(now_ms()).filter(|active| Some(active.id()) == cycle)
        else {
            return Err("target is not the active Seasonal capture cycle".into());
        };
        let request =
            source.seasonal_profile_url(cycle.url(aid).ok_or("invalid Seasonal endpoint")?);
        let raw = match tracked_profile_sync::fetch(&source.client, &request).await? {
            Profile::Found(raw) => raw,
            Profile::Missing => return Ok(json!({"outcome":"skipped","state":"not_found"})),
        };
        // Do not change the active cycle or reconstruct a new retention scope.
        let profile = serde_json::from_str(raw.get())?;
        let hours = seasonal_lifecycle::trusted(players, aid)?;
        let at = now_ms();
        let response = seasonal_capture::store(
            progression,
            &profile,
            &cycle.options(),
            aid,
            expected,
            at,
            Some(seasonal_capture::Lifecycle {
                hours,
                fence: None,
                finish: None,
            }),
        )?;
        if response["ok"] == true {
            if response["capture"]["inserted"] == true {
                tracked_profile_sync::mark_average_dirty(&format!("seasonal:{}", cycle.id()), at);
            }
            return Ok(result(&response));
        }
        if response["code"] == "version_mismatch" {
            return Ok(json!({"outcome":"retryable","state":"stale"}));
        }
        return Err("Seasonal candidate rejected by native snapshot validation".into());
    }
    let mode = if mode == Mode::Pve {
        Persistent::Pve
    } else {
        Persistent::Regular
    };
    let raw = match tracked_profile_sync::fetch(&source.client, &source.url_mode(mode, aid)).await?
    {
        Profile::Found(raw) => raw,
        Profile::Missing => return Ok(json!({"outcome":"skipped","state":"not_found"})),
    };
    let job = tracked_profile_sync::Job {
        progression: progression.into(),
        players: players.into(),
        mode,
        aid,
        expected,
    };
    let response = if matches!(mode, Persistent::Regular) {
        let levels = tarkov_xp_reference::load_at(&source.client, &source.levels_url())
            .await
            .unwrap_or_else(|_| tarkov_xp_reference::fallback().to_vec());
        tracked_profile_sync::sync_raw_with_levels(&job, &raw, &levels)?
    } else {
        tracked_profile_sync::sync_raw(&job, &raw)?
    };
    Ok(result(&response))
}

pub(crate) fn run() -> i32 {
    let args: Vec<_> = env::args_os().skip(2).collect();
    let [players, progression, mode, cycle, aid, version] = args.as_slice() else {
        eprintln!(
            "usage: tarkov-backend capture-profile-parser-candidate PLAYERS PROGRESSION MODE CYCLE_OR_DASH AID EXPECTED_VERSION"
        );
        return 2;
    };
    let operation = (|| -> Result<Value, Failure> {
        let mode = mode
            .to_str()
            .and_then(Mode::parse)
            .ok_or("unsupported parser capture mode")?;
        let cycle = match cycle.to_str() {
            Some("-") if mode != Mode::Seasonal => None,
            Some(id) if mode == Mode::Seasonal && cycle_id(id) => Some(id),
            _ => return Err("invalid parser capture cycle".into()),
        };
        let positive = |arg: &std::ffi::OsStr| {
            arg.to_str()?
                .parse::<i64>()
                .ok()
                .filter(|v| (1..=MAX_AID).contains(v))
        };
        let aid = positive(aid).ok_or("invalid candidate AID")?;
        let expected = tarkov_profile_parser::profile_updated_at(&json!(
            positive(version).ok_or("invalid candidate version")?
        ))
        .ok_or("invalid candidate version")?;
        let (players, progression) = (Path::new(players), Path::new(progression));
        if !players.is_file()
            || !progression.is_file()
            || players.canonicalize()? == progression.canonicalize()?
        {
            return Err("candidate capture requires distinct existing databases".into());
        }
        let source = Source::connect().ok_or("public profile source unavailable")?;
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?
            .block_on(capture(
                &source,
                players,
                progression,
                mode,
                cycle,
                aid,
                expected,
            ))
    })();
    match operation {
        Ok(report) => {
            crate::log_json(&report);
            if report["outcome"] == "retryable" {
                75
            } else {
                0
            }
        }
        Err(_) => {
            // Do not print data received from the upstream profile or credentials.
            eprintln!("native profile parser capture did not complete");
            1
        }
    }
}
