mod achievement_tempo;
pub mod achievements;
#[cfg(test)]
mod app_telemetry;
mod app_telemetry_v3;
pub mod arena;
mod arena_batch;
mod arena_capture;
mod arena_cohort;
mod arena_collector;
mod arena_feed;
mod arena_normalized_writer;
mod arena_profile_http;
mod arena_profile_read;
mod arena_queue;
mod arena_repair;
mod arena_risk_native;
mod arena_wire;
mod axis_access;
mod axis_archive_publish;
mod axis_archive_sync;
mod axis_archive_wire;
mod axis_editors;
mod axis_history;
mod axis_match_edits;
mod axis_match_photo;
mod axis_ocr_context;
mod axis_ocr_layout;
#[cfg(feature = "axis-ocr-onnx")]
mod axis_ocr_onnx;
#[cfg(feature = "axis-ocr-vips")]
mod axis_ocr_photo;
mod axis_ocr_tensor;
#[cfg(all(feature = "axis-ocr-onnx", feature = "axis-ocr-vips"))]
mod axis_ocr_upload;
mod axis_player_route;
mod axis_player_summary;
mod axis_review_names;
mod axis_stats;
#[cfg(all(feature = "axis-ocr-onnx", feature = "axis-ocr-vips"))]
mod axis_submission_http;
mod axis_submission_write;
mod axis_worker;
mod baseline;
mod browser_beacon;
mod cache;
mod caddy_topology;
mod community_reports;
mod compute;
mod config;
mod donation_payment;
mod favorites_schema;
mod helper_reviews;
mod home_coverage;
mod home_coverage_sampler;
mod http;
mod language;
mod leaderboard;
mod mastery_reference;
mod night_ranges;
mod nonregular_risk;
mod operator_profile_sync;
mod persistent;
mod persistent_profile_view;
mod player_risk;
mod players_core_schema;
mod profile_admission;
mod profile_drain_rounds;
mod profile_enrichment;
mod profile_nightly;
mod profile_parser_candidates;
mod progression;
mod progression_aggregates;
mod progression_pending;
mod progression_publication_cycle;
mod progression_timeline;
mod publication_nightly;
mod pve_collector;
mod pve_feed;
mod pve_queue;
mod pve_risk_sql;
mod pve_seed;
mod rank_nightly;
pub mod reference;
mod regular_profile_http;
mod regular_risk;
mod regular_risk_sql;
mod search;
mod seasonal_ban;
mod seasonal_capture;
mod seasonal_capture_drain;
mod seasonal_collector;
mod seasonal_feed;
mod seasonal_helper;
mod seasonal_lifecycle;
mod seasonal_linked;
mod seasonal_manual_capture;
mod seasonal_operator;
mod seasonal_perks;
mod seasonal_population;
mod seasonal_portrait;
mod seasonal_probe;
mod seasonal_profile_http;
mod seasonal_queue;
mod seasonal_reader;
mod seasonal_refresh_http;
mod seasonal_refresh_state;
mod seasonal_risk_owners;
mod seasonal_risk_sql;
mod seasonal_scanner_prep;
mod seasonal_scanner_run;
mod seasonal_wire;
mod security_contact;
mod showcase;
mod showcase_admin;
mod site_support_admin;
mod snapshot_capture;
mod snapshot_normalization;
mod snapshot_upstream;
mod storage;
mod stored_profile_publication;
mod support_content;
mod tarkov_profile_parser;
mod tarkov_xp_reference;
mod tracked_profile_sync;
mod tracked_pve_http;
mod ui;
mod upstream_index;

mod nickname_history;
mod portrait;

use axum::{
    Json, Router,
    routing::{any, get},
};
use serde_json::json;
use std::{
    env,
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};

mod pageview;

pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}

pub fn log_json(value: &serde_json::Value) {
    use std::io::Write;
    let _ = writeln!(std::io::stdout().lock(), "{value}");
}
mod arena_history_payload;
mod average_cycle;
mod average_refresh;
mod average_writer;
#[cfg(unix)]
mod backup_archive;
mod backup_snapshot;

mod achievement_baseline_cycle;
mod pve_achievement_baseline;
mod regular_risk_owner_publish;
mod regular_risk_reference_backfill;

mod night_scope;

fn main() {
    if let Some(command) = env::args_os().nth(1) {
        let command = command.to_string_lossy();
        let args: Vec<_> = env::args_os().collect();
        let path = |i: usize| {
            args.get(i)
                .map(std::path::Path::new)
                .ok_or(axum::http::StatusCode::BAD_REQUEST)
        };
        let result = match command.as_ref() {
            "app-v3-keygen" => Some(path(2).and_then(app_telemetry_v3::run_keygen)),
            "app-v3-privacy-issue" => Some(path(2).and_then(|r| {
                let purpose = args
                    .get(3)
                    .and_then(|s| s.to_str())
                    .ok_or(axum::http::StatusCode::BAD_REQUEST)?;
                path(4).and_then(|out| app_telemetry_v3::run_privacy_issue(r, purpose, out))
            })),
            "app-v3-privacy-case-status" => Some(path(2).and_then(|r| {
                let case = args
                    .get(3)
                    .and_then(|s| s.to_str())
                    .ok_or(axum::http::StatusCode::BAD_REQUEST)?;
                app_telemetry_v3::run_privacy_case_status(r, case)
            })),
            "app-v3-erase-begin" => Some(path(2).and_then(|r| {
                let case = args
                    .get(3)
                    .and_then(|s| s.to_str())
                    .ok_or(axum::http::StatusCode::BAD_REQUEST)?;
                path(4).and_then(|out| app_telemetry_v3::run_erase_begin(r, case, out))
            })),
            "app-v3-erase-hold" => Some(path(2).and_then(|v| {
                path(3).and_then(|a| {
                    path(4).and_then(|k| {
                        path(5).and_then(|req| {
                            path(6)
                                .and_then(|out| app_telemetry_v3::run_erase_hold(v, a, k, req, out))
                        })
                    })
                })
            })),
            "app-v3-erase-indeterminate" => Some(path(2).and_then(|v| {
                let case = args
                    .get(5)
                    .and_then(|s| s.to_str())
                    .ok_or(axum::http::StatusCode::BAD_REQUEST)?;
                let reason = args
                    .get(6)
                    .and_then(|s| s.to_str())
                    .ok_or(axum::http::StatusCode::BAD_REQUEST)?;
                path(3).and_then(|a| {
                    path(4).and_then(|k| {
                        path(7).and_then(|out| {
                            app_telemetry_v3::run_erase_indeterminate(v, a, k, case, reason, out)
                        })
                    })
                })
            })),
            "app-v3-erase-apply" => Some(path(2).and_then(|r| {
                path(3).and_then(|permit| app_telemetry_v3::run_erase_apply(r, permit))
            })),
            "app-v3-vault-init" => Some(
                path(2).and_then(|v| path(3).and_then(|k| app_telemetry_v3::run_vault_init(v, k))),
            ),
            "app-v3-owner-protection-check" => {
                Some(path(2).and_then(app_telemetry_v3::run_owner_protection_check))
            }
            "app-v3-anchor-init" => Some(path(2).and_then(|a| {
                path(3)
                    .and_then(|v| path(4).and_then(|k| app_telemetry_v3::run_anchor_init(a, v, k)))
            })),
            "app-v3-vault-incoming" => Some(path(2).and_then(|v| {
                path(3).and_then(|a| {
                    path(4).and_then(|m| app_telemetry_v3::run_vault_incoming(v, a, m))
                })
            })),
            "app-v3-export" => {
                Some(path(2).and_then(|r| path(3).and_then(|d| app_telemetry_v3::run_export(r, d))))
            }
            "app-v3-offhost-sign" => Some(path(2).and_then(|b| {
                path(3).and_then(|v| {
                    path(4).and_then(|a| {
                        path(5).and_then(|k| app_telemetry_v3::run_offhost_sign(b, v, a, k))
                    })
                })
            })),
            "app-v3-import-receipt" => Some(
                path(2)
                    .and_then(|r| path(3).and_then(|p| app_telemetry_v3::run_import_receipt(r, p))),
            ),
            "app-v3-vault-gc" => Some(path(2).and_then(app_telemetry_v3::run_vault_gc)),
            "app-v3-clean-export" => Some(
                path(2)
                    .and_then(|r| path(3).and_then(|p| app_telemetry_v3::run_clean_export(r, p))),
            ),
            "app-v3-retention-only" => Some(path(2).and_then(app_telemetry_v3::run_retention_only)),
            "app-v3-restore-gc" => Some(path(2).and_then(app_telemetry_v3::run_restore_gc)),
            "app-v3-restore" => Some(path(2).and_then(|v| {
                path(3).and_then(|a| {
                    path(4).and_then(|r| {
                        args.get(5)
                            .and_then(|x| x.to_str())
                            .ok_or(axum::http::StatusCode::BAD_REQUEST)
                            .and_then(|k| app_telemetry_v3::run_restore(v, a, r, k))
                    })
                })
            })),
            _ => None,
        };
        if let Some(result) = result {
            if result.is_err() {
                eprintln!("APP v3 operator command refused");
                std::process::exit(2);
            }
            return;
        }
    }
    if let Some(command) = env::args_os().nth(1)
        && (command == "app-v3-maintain" || command == "app-v3-status")
    {
        let args: Vec<_> = env::args_os().collect();
        let result = if args.len() != 3 {
            Err(axum::http::StatusCode::BAD_REQUEST)
        } else if command == "app-v3-maintain" {
            app_telemetry_v3::run_maintenance(std::path::Path::new(&args[2]))
        } else {
            app_telemetry_v3::run_status(std::path::Path::new(&args[2]))
        };
        if result.is_err() {
            eprintln!("APP v3 maintenance/status refused");
            std::process::exit(2);
        }
        return;
    }

    if env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("app-v3-init")) {
        let args: Vec<_> = env::args_os().collect();
        if args.len() != 3 || app_telemetry_v3::run_init(std::path::Path::new(&args[2])).is_err() {
            eprintln!("APP v3 init refused; requires fresh dedicated private directory");
            std::process::exit(2);
        }
        return;
    }

    if night_scope::validate().is_err() {
        eprintln!("offseason requires explicitly disabled Seasonal without a cycle ID");
        std::process::exit(2);
    }
    if env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("init-favorites-schema")) {
        std::process::exit(favorites_schema::run());
    }
    if env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("restore-sqlite-backup-set")) {
        #[cfg(target_os = "linux")]
        std::process::exit(backup_archive::run_restore());
        #[cfg(not(target_os = "linux"))]
        {
            eprintln!("restore-sqlite-backup-set requires Linux atomic no-clobber rename");
            std::process::exit(2);
        }
    }
    if env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("archive-sqlite-backup-set")) {
        #[cfg(target_os = "linux")]
        std::process::exit(backup_archive::run_set());
        #[cfg(not(target_os = "linux"))]
        {
            eprintln!("archive-sqlite-backup-set requires Linux atomic no-clobber rename");
            std::process::exit(2);
        }
    }
    if env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("verify-sqlite-backup")) {
        std::process::exit(backup_snapshot::run());
    }
    if env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("init-players-core-schema")) {
        std::process::exit(players_core_schema::run());
    }
    if env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("archive-sqlite-backup")) {
        #[cfg(unix)]
        std::process::exit(backup_archive::run());
        #[cfg(not(unix))]
        {
            eprintln!("archive-sqlite-backup requires Unix file and filesystem semantics");
            std::process::exit(2);
        }
    }
    if env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("run-native-ranks")) {
        std::process::exit(rank_nightly::run());
    }
    if env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("run-native-publications")) {
        std::process::exit(publication_nightly::run());
    }
    if env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("run-native-profile-night")) {
        std::process::exit(profile_nightly::run());
    }
    if env::args_os().nth(1).as_deref()
        == Some(std::ffi::OsStr::new("capture-profile-parser-candidate"))
    {
        std::process::exit(profile_parser_candidates::run_capture());
    }
    if env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("refresh-profile-parser-debt"))
    {
        std::process::exit(profile_parser_candidates::run_refresh());
    }
    if env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("scan-profile-parser-debt")) {
        std::process::exit(profile_parser_candidates::run());
    }
    if env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("drain-profile-queues")) {
        std::process::exit(profile_drain_rounds::run());
    }

    if env::args_os().nth(1).as_deref()
        == Some(std::ffi::OsStr::new("normalize-pending-progression"))
    {
        std::process::exit(progression_pending::run());
    }
    if env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("materialize-progression-due"))
    {
        std::process::exit(progression_publication_cycle::run());
    }
    if env::args_os().nth(1).as_deref()
        == Some(std::ffi::OsStr::new("publish-pve-achievement-baseline"))
    {
        std::process::exit(pve_achievement_baseline::run(false));
    }
    if env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("publish-regular-risk-owners"))
    {
        std::process::exit(regular_risk_owner_publish::run());
    }
    if env::args_os().nth(1).as_deref()
        == Some(std::ffi::OsStr::new("publish-regular-achievement-baseline"))
    {
        std::process::exit(pve_achievement_baseline::run(true));
    }
    if env::args_os().nth(1).as_deref()
        == Some(std::ffi::OsStr::new("backfill-regular-risk-references"))
    {
        std::process::exit(regular_risk_reference_backfill::run());
    }
    if env::args_os().nth(1).as_deref()
        == Some(std::ffi::OsStr::new(
            "materialize-achievement-baselines-due",
        ))
    {
        std::process::exit(achievement_baseline_cycle::run());
    }
    if env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("write-average-publication")) {
        std::process::exit(average_writer::run());
    }
    if env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("refresh-average-publication"))
    {
        std::process::exit(average_refresh::run());
    }
    if env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("materialize-average-due")) {
        std::process::exit(average_cycle::run());
    }
    if env::args_os().nth(1).as_deref()
        == Some(std::ffi::OsStr::new("read-leaderboard-arena-source"))
    {
        std::process::exit(leaderboard::arena_candidates::run());
    }
    if env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("publish-leaderboard-arena")) {
        std::process::exit(leaderboard::arena_publish::run(false));
    }
    if env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("refresh-leaderboard-arena")) {
        std::process::exit(leaderboard::arena_publish::run(true));
    }
    if env::args_os().nth(1).as_deref()
        == Some(std::ffi::OsStr::new("read-leaderboard-standard-source"))
    {
        std::process::exit(leaderboard::standard_source::run());
    }
    if env::args_os().nth(1).as_deref()
        == Some(std::ffi::OsStr::new("materialize-leaderboard-candidates"))
    {
        std::process::exit(leaderboard::candidate::run());
    }
    if env::args_os().nth(1).as_deref()
        == Some(std::ffi::OsStr::new("publish-leaderboard-standard"))
    {
        std::process::exit(leaderboard::standard_publish::run(false));
    }
    if env::args_os().nth(1).as_deref()
        == Some(std::ffi::OsStr::new("refresh-leaderboard-standard"))
    {
        std::process::exit(leaderboard::standard_publish::run(true));
    }
    if env::args_os().nth(1).as_deref()
        == Some(std::ffi::OsStr::new("install-leaderboard-profile-journal"))
    {
        std::process::exit(leaderboard::profile_journal::run(false));
    }
    if env::args_os().nth(1).as_deref()
        == Some(std::ffi::OsStr::new("read-leaderboard-seasonal-source"))
    {
        std::process::exit(leaderboard::seasonal_source::run());
    }
    if env::args_os().nth(1).as_deref()
        == Some(std::ffi::OsStr::new("install-leaderboard-seasonal-journal"))
    {
        std::process::exit(leaderboard::profile_journal::run(true));
    }
    if env::args_os().nth(1).as_deref()
        == Some(std::ffi::OsStr::new("refresh-leaderboard-seasonal"))
    {
        std::process::exit(leaderboard::standard_publish::run_seasonal());
    }
    if env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("write-leaderboard-delta")) {
        std::process::exit(leaderboard::full_writer::run(true));
    }
    if env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("write-leaderboard-snapshot"))
    {
        std::process::exit(leaderboard::full_writer::run(false));
    }
    if env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("serve-profile-admission")) {
        if profile_admission::run().is_err() {
            eprintln!("Profile admission configuration or listener unavailable");
            std::process::exit(1);
        }
        return;
    }
    #[cfg(debug_assertions)]
    if env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("test-support-payment-qr")) {
        std::process::exit(donation_payment::normalize_fixture::run());
    }
    #[cfg(debug_assertions)]
    if env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("test-support-payment-edit")) {
        std::process::exit(donation_payment::edit::run_fixture());
    }
    if env::args_os().nth(1).as_deref()
        == Some(std::ffi::OsStr::new("read-admin-health-diagnostics"))
    {
        std::process::exit(admin_traffic::health::run());
    }
    if env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("list-admin-accounts")) {
        std::process::exit(admin_traffic::accounts::run());
    }
    if env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("read-legacy-seasonal-series"))
    {
        std::process::exit(progression_timeline::legacy::run());
    }
    if env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("refresh-seasonal-risk")) {
        std::process::exit(seasonal_risk_sql::run());
    }
    if env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("seasonal-risk-owners")) {
        std::process::exit(seasonal_risk_owners::run());
    }
    if env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("refresh-pve-risk")) {
        std::process::exit(pve_risk_sql::run());
    }
    if env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("score-nonregular-risk")) {
        std::process::exit(nonregular_risk::run());
    }
    if env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("refresh-regular-risk")) {
        std::process::exit(regular_risk_sql::run());
    }
    if env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("score-regular-risk")) {
        std::process::exit(regular_risk::run());
    }
    if env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("render-persistent-profile")) {
        std::process::exit(persistent_profile_view::run());
    }
    if env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("stage-caddy-native-upstream"))
    {
        std::process::exit(caddy_topology::run());
    }
    if env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("capture-axis-upload")) {
        #[cfg(feature = "axis-ocr-vips")]
        let result = axis_submission_write::capture_cli(&env::args().skip(2).collect::<Vec<_>>());
        #[cfg(not(feature = "axis-ocr-vips"))]
        let result = Err::<serde_json::Value, _>("this build lacks the axis-ocr-vips feature");
        match result {
            Ok(result) => println!("{result}"),
            Err(error) => {
                eprintln!("AXIS native capture failed: {error}");
                std::process::exit(1);
            }
        }
        return;
    }
    if env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("store-axis-upload")) {
        match axis_submission_write::run(&env::args().skip(2).collect::<Vec<_>>()) {
            Ok(result) => println!("{result}"),
            Err(error) => {
                eprintln!("AXIS native submission failed: {error}");
                std::process::exit(1);
            }
        }
        return;
    }
    if env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("validate-axis-upload")) {
        match axis_review_names::check_upload(&env::args().skip(2).collect::<Vec<_>>()) {
            Ok(result) => println!("{result}"),
            Err(error) => {
                eprintln!("AXIS upload validation failed: {error}");
                std::process::exit(1);
            }
        }
        return;
    }
    if env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("recognize-axis-upload")) {
        #[cfg(all(feature = "axis-ocr-onnx", feature = "axis-ocr-vips"))]
        let result = axis_ocr_upload::run(&env::args().skip(2).collect::<Vec<_>>());
        #[cfg(not(all(feature = "axis-ocr-onnx", feature = "axis-ocr-vips")))]
        let result = Err::<serde_json::Value, _>(
            "this build lacks the combined axis-ocr-onnx and axis-ocr-vips features",
        );
        match result {
            Ok(result) => println!("{result}"),
            Err(error) => {
                eprintln!("AXIS native upload failed: {error}");
                std::process::exit(1);
            }
        }
        return;
    }
    if env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("normalize-axis-photo")) {
        #[cfg(feature = "axis-ocr-vips")]
        let result = axis_ocr_photo::run(&env::args().skip(2).collect::<Vec<_>>());
        #[cfg(not(feature = "axis-ocr-vips"))]
        let result = Err::<serde_json::Value, _>("this build lacks the axis-ocr-vips feature");
        match result {
            Ok(result) => println!("{result}"),
            Err(error) => {
                eprintln!("AXIS native photo failed: {error}");
                std::process::exit(1);
            }
        }
        return;
    }
    if env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("recognize-axis-ocr")) {
        #[cfg(feature = "axis-ocr-onnx")]
        let result = axis_ocr_onnx::run(&env::args().skip(2).collect::<Vec<_>>());
        #[cfg(not(feature = "axis-ocr-onnx"))]
        let result = Err::<serde_json::Value, _>("this build lacks the axis-ocr-onnx feature");
        match result {
            Ok(result) => println!("{result}"),
            Err(error) => {
                eprintln!("AXIS native OCR failed: {error}");
                std::process::exit(1);
            }
        }
        return;
    }
    if env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("axis-ocr-layout")) {
        match axis_ocr_layout::run(&env::args().skip(2).collect::<Vec<_>>()) {
            Ok(result) => println!("{result}"),
            Err(error) => {
                eprintln!("AXIS OCR layout failed: {error}");
                std::process::exit(1);
            }
        }
        return;
    }
    if env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("axis-ocr-tensor")) {
        match axis_ocr_tensor::run(&env::args().skip(2).collect::<Vec<_>>()) {
            Ok(result) => println!("{result}"),
            Err(error) => {
                eprintln!("AXIS OCR tensor failed: {error}");
                std::process::exit(1);
            }
        }
        return;
    }
    if env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("edit-axis-stats")) {
        match axis_match_edits::run(&env::args().skip(2).collect::<Vec<_>>()) {
            Ok(result) => println!("{result}"),
            Err(error) => {
                eprintln!("AXIS manual match edit failed: {error}");
                std::process::exit(1);
            }
        }
        return;
    }
    if env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("recheck-axis-review")) {
        match axis_review_names::run(&env::args().skip(2).collect::<Vec<_>>()) {
            Ok(result) => println!("{result}"),
            Err(error) => {
                eprintln!("AXIS review verification failed: {error}");
                std::process::exit(1);
            }
        }
        return;
    }
    if env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("summarize-axis-player")) {
        match axis_player_summary::run(&env::args().skip(2).collect::<Vec<_>>()) {
            Ok(result) => println!("{result}"),
            Err(error) => {
                eprintln!("AXIS player summary failed: {error}");
                std::process::exit(1);
            }
        }
        return;
    }
    if env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("run-axis-worker")) {
        match axis_worker::run(&env::args().skip(2).collect::<Vec<_>>()) {
            Ok(true) => return,
            Ok(false) => std::process::exit(1),
            Err(error) => {
                eprintln!("AXIS worker configuration failed: {error}");
                std::process::exit(1);
            }
        }
    }
    if env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("sync-axis-archive")) {
        match axis_archive_sync::run(&env::args().skip(2).collect::<Vec<_>>()) {
            Ok(result) => println!("{result}"),
            Err(error) => {
                eprintln!("AXIS archive sync failed: {error}");
                std::process::exit(1);
            }
        }
        return;
    }
    if env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("publish-axis-archive")) {
        match axis_archive_publish::run(&env::args().skip(2).collect::<Vec<_>>()) {
            Ok(result) => println!("{result}"),
            Err(error) => {
                eprintln!("AXIS archive publication failed: {error}");
                std::process::exit(1);
            }
        }
        return;
    }
    if env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("parse-axis-history")) {
        match axis_archive_wire::run(&env::args().skip(2).collect::<Vec<_>>()) {
            Ok(page) => println!("{}", json!(page)),
            Err(error) => {
                eprintln!("AXIS archive validation failed: {error}");
                std::process::exit(1);
            }
        }
        return;
    }
    if env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("sample-home-coverage")) {
        std::process::exit(home_coverage_sampler::run());
    }
    if env::args_os().nth(1).as_deref()
        == Some(std::ffi::OsStr::new("materialize-achievement-tempo"))
    {
        match achievement_tempo::run() {
            Ok(true) => return,
            Ok(false) => std::process::exit(1),
            Err(e) => {
                eprintln!("achievement tempo failed: {e}");
                std::process::exit(1)
            }
        }
    }
    if env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("sync-weapon-mastery")) {
        std::process::exit(mastery_reference::run());
    }
    if env::args_os().nth(1).as_deref()
        == Some(std::ffi::OsStr::new("refresh-seasonal-achievements"))
    {
        std::process::exit(reference::scoped::run());
    }
    if env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("render-seasonal-enriched")) {
        std::process::exit(profile_enrichment::run_seasonal());
    }
    if env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("render-seasonal-profile")) {
        std::process::exit(seasonal_portrait::run());
    }
    if env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("read-seasonal-profile")) {
        std::process::exit(seasonal_reader::run());
    }
    if env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("manage-seasonal-refresh")) {
        std::process::exit(seasonal_refresh_state::run());
    }
    if env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("associate-seasonal-pvp")) {
        std::process::exit(seasonal_linked::run());
    }
    if env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("prepare-seasonal-scanner")) {
        std::process::exit(seasonal_scanner_prep::run());
    }
    if env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("probe-seasonal-start")) {
        return seasonal_probe::run();
    }
    if env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("sync-seasonal-profiles")) {
        std::process::exit(seasonal_collector::run());
    }
    if env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("poll-seasonal-profile-feed"))
    {
        std::process::exit(seasonal_feed::run());
    }
    if env::args_os().nth(1).as_deref()
        == Some(std::ffi::OsStr::new("drain-seasonal-profile-queue"))
    {
        std::process::exit(seasonal_queue::run());
    }
    if env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("record-seasonal-capture")) {
        std::process::exit(seasonal_lifecycle::run());
    }
    if env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("capture-seasonal-profile")) {
        std::process::exit(seasonal_capture::run());
    }
    if env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("parse-seasonal-profile")) {
        std::process::exit(seasonal_wire::run());
    }
    if env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("sync-arena-profiles")) {
        std::process::exit(arena_collector::run());
    }
    if env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("repair-arena-parser-history"))
    {
        std::process::exit(arena_repair::run());
    }
    if env::args_os().nth(1).as_deref()
        == Some(std::ffi::OsStr::new("reconcile-arena-profile-feed"))
    {
        std::process::exit(arena_feed::run());
    }
    if env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("drain-arena-profile-queue")) {
        std::process::exit(arena_queue::run());
    }
    if env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("sync-arena-profile")) {
        std::process::exit(arena_capture::run_live());
    }
    if env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("refresh-arena-risk")) {
        std::process::exit(arena_risk_native::run());
    }
    if env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("publish-arena-profile")) {
        std::process::exit(arena_capture::run());
    }
    if env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("store-arena-normalized")) {
        std::process::exit(arena_normalized_writer::run());
    }
    if env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("parse-arena-profile")) {
        std::process::exit(arena_wire::run());
    }
    if env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("sync-regular-profiles")) {
        std::process::exit(pve_collector::run_regular());
    }
    if env::args_os().nth(1).as_deref()
        == Some(std::ffi::OsStr::new("reconcile-regular-profile-feed"))
    {
        std::process::exit(pve_feed::run_regular());
    }
    if env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("drain-regular-profile-queue"))
    {
        std::process::exit(pve_queue::run_regular());
    }
    if env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("sync-pve-profiles")) {
        std::process::exit(pve_collector::run());
    }
    if env::args_os().nth(1).as_deref()
        == Some(std::ffi::OsStr::new("seed-pve-progression-baselines"))
    {
        std::process::exit(pve_seed::run());
    }
    if env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("drain-pve-profile-queue")) {
        std::process::exit(pve_queue::run());
    }
    if env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("reconcile-pve-profile-feed"))
    {
        std::process::exit(pve_feed::run());
    }
    if env::args_os().nth(1).as_deref()
        == Some(std::ffi::OsStr::new("refresh-progression-aggregates"))
    {
        std::process::exit(progression_aggregates::run_cli());
    }
    if env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("sync-axis-standings")) {
        match axis_standings_sync::run(&env::args().skip(2).collect::<Vec<_>>()) {
            Ok(value) => println!("{value}"),
            Err(error) => {
                eprintln!("AXIS standings sync failed: {error}");
                std::process::exit(1);
            }
        }
        return;
    }
    if env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("sync-persistent-profile")) {
        std::process::exit(tracked_profile_sync::run());
    }
    if env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("publish-public-profile")) {
        std::process::exit(stored_profile_publication::run());
    }
    if env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("capture-public-profile")) {
        std::process::exit(snapshot_upstream::run());
    }
    if env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("capture-persistent-snapshot"))
    {
        std::process::exit(snapshot_capture::run());
    }
    if env::args_os().nth(1).as_deref()
        == Some(std::ffi::OsStr::new("normalize-persistent-progression"))
    {
        std::process::exit(snapshot_normalization::run());
    }
    if env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("profile-levels")) {
        std::process::exit(tarkov_xp_reference::run());
    }
    if env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("parse-persistent-profile")) {
        std::process::exit(tarkov_profile_parser::run());
    }
    if env::args_os().nth(1).as_deref()
        == Some(std::ffi::OsStr::new("materialize-progression-population"))
    {
        match progression_timeline::population::run(&env::args().skip(2).collect::<Vec<_>>()) {
            Ok(result) => println!("{result}"),
            Err(error) => {
                eprintln!("Rust progression population failed: {error}");
                let code = match error.downcast_ref::<rusqlite::Error>() {
                    Some(rusqlite::Error::SqliteFailure(error, _)) => {
                        match error.extended_code & 255 {
                            code @ (5 | 6) => code,
                            _ => 1,
                        }
                    }
                    _ => 1,
                };
                std::process::exit(code);
            }
        }
        return;
    }
    if env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("stage-night-feeds")) {
        if let Err(e) = night_ranges::stage() {
            eprintln!("night feed staging failed: {e}");
            std::process::exit(1)
        }
        println!("{}", serde_json::json!({"ok":true}));
        return;
    }
    if env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("sync-nickname-index")) {
        match upstream_index::run(&env::args().skip(2).collect::<Vec<_>>()) {
            Ok(value) => println!("{value}"),
            Err(e) => {
                eprintln!("nickname index sync failed: {e}");
                std::process::exit(1)
            }
        };
        return;
    }
    // Only the argument-free container entrypoint is allowed to start HTTP.
    // Unknown or unavailable worker commands must not start a second listener.
    if env::args_os().nth(1).is_some() {
        eprintln!("Unknown tarkov-backend command; start HTTP with no arguments");
        std::process::exit(2);
    }
    #[cfg(target_os = "linux")]
    seasonal_probe::apply_web_promotion();
    if let Err(error) = serve() {
        eprintln!("Rust API failed: {error}");
        std::process::exit(1)
    }
}
#[tokio::main(flavor = "multi_thread", worker_threads = 2)]
async fn serve() -> Result<(), Box<dyn std::error::Error>> {
    let ui_enabled = ui_selector("ARENA_UI_UPSTREAM")?;
    let site_entry_enabled = env::var("RUST_SITE_ENTRY_ENABLED").as_deref() == Ok("true");
    let leaderboard_ui = env::var("RUST_LEADERBOARD_SSR_ENABLED").as_deref() == Ok("true");
    if leaderboard_ui && env::var("LEADERBOARD_ENABLED").as_deref() == Ok("false") {
        return Err(
            std::io::Error::other("Leaderboard SSR requires the native leaderboard API").into(),
        );
    }
    let about_enabled = std::env::var("RUST_ABOUT_SSR_ENABLED").as_deref() == Ok("true");
    let community_enabled = std::env::var("RUST_COMMUNITY_SSR_ENABLED").as_deref() == Ok("true");
    let compare_enabled = env::var("RUST_COMPARE_SSR_ENABLED").as_deref() == Ok("true");
    let home_enabled = env::var("RUST_HOME_SSR_ENABLED").as_deref() == Ok("true");
    let player_enabled = env::var("RUST_PLAYER_SSR_ENABLED").as_deref() == Ok("true");
    let population_enabled = env::var("RUST_POPULATION_SSR_ENABLED").as_deref() == Ok("true");
    let account_enabled = env::var("RUST_ACCOUNT_SSR_ENABLED").as_deref() == Ok("true");
    let support_enabled = env::var("RUST_SUPPORT_SSR_ENABLED").as_deref() == Ok("true");
    let admin_enabled = env::var("RUST_ADMIN_SSR_ENABLED").as_deref() == Ok("true");
    let worker = compute::Worker::start().map_err(std::io::Error::other)?;
    if env::var("RUST_REQUIRE_COHORT_CONTRACT").as_deref() == Ok("true")
        && let Err(failure) = worker.require_native_contract().await
    {
        worker.stop().await;
        return Err(std::io::Error::other(format!(
            "Rust cohort worker does not satisfy the required native contract ({})",
            failure.reason
        ))
        .into());
    }
    let storage = storage::Storage::start();
    let shutdown_storage = storage.clone();
    let config = config::Config::from_env().with_archives();
    let portrait = portrait::router(config.clone())?;
    let showcase = showcase::Showcase::start(config.clone());
    let operator_status = operator_status::router(config.clone());
    let progression = progression::ProgressionService::new(storage.clone(), config.clone());
    let cache = cache::Cache::new(storage.clone(), worker.clone());
    let reference = reference::Reference::new(storage.clone()).map_err(std::io::Error::other)?;
    let achievements =
        achievements::AchievementsService::new(cache.clone(), storage.clone(), reference.clone());
    let arena = arena::ArenaService::new(cache.clone(), storage.clone());
    let persistent =
        persistent::PersistentService::new(cache.clone(), storage.clone(), arena.clone());
    let community_reports = community_reports::router(config.clone());
    let site_ui = if ui_enabled
        || site_entry_enabled
        || admin_enabled
        || support_enabled
        || account_enabled
        || population_enabled
        || player_enabled
        || home_enabled
        || compare_enabled
        || about_enabled
        || community_enabled
        || leaderboard_ui
    {
        Some(
            ui::Ui::start(arena.clone(), &config, about_enabled, community_enabled)
                .and_then(|ui| ui.with_compare(compare_enabled, &config))
                .and_then(|ui| ui.with_home(home_enabled))
                .and_then(|ui| ui.with_player(player_enabled, &config, worker.clone()))
                .and_then(|ui| ui.with_population(population_enabled, ui_enabled, &config))
                .and_then(|ui| ui.with_account(account_enabled))
                .and_then(|ui| ui.with_support(support_enabled))
                .and_then(|ui| ui.with_admin(admin_enabled))
                .and_then(|ui| ui.with_leaderboard(leaderboard_ui))
                .map_err(std::io::Error::other)?,
        )
    } else {
        None
    };
    let search = search::Search::new(storage.clone(), config.clone());
    let state = Arc::new(http::App {
        config: config.clone(),
        cache: cache.clone(),
        storage,
        profile_reads: Default::default(),
    });
    let app = Router::new()
        .route("/api/seasonal/cycles", get(http::seasons))
        .route("/api/leaderboard", get(leaderboard::get))
        .route(
            "/api/leaderboard/rank",
            get(leaderboard::rank)
                .options(http::options)
                .fallback(http::method_not_allowed),
        )
        .route("/api/leaderboard/rank/", any(http::trailing))
        .route(
            "/api/language",
            get(language::get)
                .options(http::options)
                .fallback(http::method_not_allowed),
        )
        .route("/api/language/", any(http::trailing))
        .route(
            "/api/axis-league/statistics",
            get(axis_stats::get)
                .options(http::options)
                .fallback(http::method_not_allowed),
        )
        .route("/api/axis-league/statistics/", any(http::trailing))
        .route(
            "/api/seasonal/cohort",
            get(http::cohort)
                .options(http::options)
                .fallback(http::method_not_allowed),
        )
        .route("/api/seasonal/cohort/", any(http::trailing))
        .route(
            "/healthz",
            get(|| async { Json(json!({"status":"ok","service":"rust-api"})) }),
        )
        .with_state(state.clone())
        .merge(browser_beacon::router())
        .merge(seasonal_helper::router(&config))
        .merge(
            Router::new()
                .route(
                    "/api/seasonal/average",
                    get(seasonal_population::get)
                        .options(http::options)
                        .fallback(http::method_not_allowed),
                )
                .route("/api/seasonal/average/", any(http::trailing))
                .route(
                    "/api/average",
                    get(persistent::average_get)
                        .options(http::options)
                        .fallback(http::method_not_allowed),
                )
                .route("/api/average/", any(http::trailing))
                .route(
                    "/api/average/metrics",
                    get(persistent::metrics_get)
                        .options(http::options)
                        .fallback(http::method_not_allowed),
                )
                .route("/api/average/metrics/", any(http::trailing))
                .with_state(persistent)
                .merge(community_reports),
        )
        .merge(
            Router::new()
                .route(
                    "/api/player/search",
                    get(search::get)
                        .options(http::options)
                        .fallback(http::method_not_allowed),
                )
                .route("/api/player/search/", any(http::trailing))
                .with_state(search),
        )
        .merge(
            Router::new()
                .route(
                    "/api/home/showcase",
                    get(showcase::get)
                        .options(http::options)
                        .fallback(http::method_not_allowed),
                )
                .route("/api/home/showcase/", any(http::trailing))
                .with_state(showcase)
                .merge(admin_health::router())
                .merge(admin_data_freshness::router(&config))
                .merge(admin_moderation::router()),
        )
        .merge(
            Router::new()
                .route(
                    "/api/progression/average",
                    get(progression::get)
                        .options(http::options)
                        .fallback(http::method_not_allowed),
                )
                .route("/api/progression/average/", any(http::trailing))
                .with_state(progression),
        )
        .merge(operator_status);
    let app = app.merge(
        Router::new()
            .route(
                "/api/average/achievements",
                get(achievements::get)
                    .options(http::options)
                    .fallback(http::method_not_allowed),
            )
            .route("/api/average/achievements/", any(http::trailing))
            .with_state(achievements)
            .merge(axis_standings::router(
                env::var("NODE_ENV").as_deref() == Ok("production"),
            )?),
    );
    let app = if ui_selector("ARENA_BATCH_API_UPSTREAM")? {
        app.merge(arena_batch::router(
            state.clone(),
            arena.publication_enabled,
        ))
    } else {
        app
    };
    let app = if ui_selector("BASELINE_API_UPSTREAM")? {
        app.merge(baseline::router(cache.clone(), state.storage.clone()))
    } else {
        app
    };
    let preview_modes = leaderboard::preview::Modes::from_env(site_entry_enabled && leaderboard_ui);
    let app = if preview_modes.any() {
        app.merge(leaderboard::preview_router(state.clone(), preview_modes))
    } else {
        app
    };
    let arena_profile = env::var("RUST_ARENA_PROFILE_API_ENABLED").as_deref() == Ok("true");
    let regular_profile = env::var("RUST_REGULAR_PROFILE_API_ENABLED").as_deref() == Ok("true");
    let pve_profile = env::var("RUST_PVE_PROFILE_API_ENABLED").as_deref() == Ok("true");
    let seasonal_profile = env::var("RUST_SEASONAL_PROFILE_API_ENABLED").as_deref() == Ok("true");
    let arena_drain = arena_profile.then(seasonal_capture_drain::Drain::new);
    let seasonal_drain = seasonal_profile.then(seasonal_capture_drain::Drain::new);
    let persistent_drain =
        (regular_profile || pve_profile).then(seasonal_capture_drain::Drain::new);
    let app = if arena_profile || regular_profile || pve_profile || seasonal_profile {
        let regular = persistent_drain.as_ref().map(|drain| {
            regular_profile_http::Service::new(
                state.clone(),
                worker.clone(),
                reference.clone(),
                drain.clone(),
            )
        });
        let seasonal = seasonal_drain.as_ref().map(|drain| {
            seasonal_profile_http::Service::new(state.clone(), reference, drain.clone())
        });
        app.merge(arena_profile_http::router(
            state.clone(),
            arena_drain.clone(),
            regular_profile,
            pve_profile,
            regular,
            seasonal,
        ))
    } else {
        app
    };
    let arena_cohort_enabled = ui_selector("ARENA_COHORT_API_UPSTREAM")?;
    let persistent_cohort_enabled =
        env::var("RUST_PERSISTENT_COHORT_API_ENABLED").as_deref() == Ok("true");
    let app = if arena_cohort_enabled || persistent_cohort_enabled {
        app.merge(arena_cohort::router(
            state,
            arena_cohort_enabled,
            persistent_cohort_enabled,
        )?)
    } else {
        app
    };
    let app = if ui_selector("PLAYER_RISK_API_UPSTREAM")? {
        app.merge(player_risk::router(config.clone()))
    } else {
        app
    };
    let app = if env::var("HOME_COVERAGE_API_UPSTREAM").as_deref() == Ok("web:3001") {
        app.merge(home_coverage::router())
    } else {
        app
    };
    let app = app.merge(donation_payment::router());
    let app = app.merge(app_telemetry_v3::router(config.clone()));
    let favorites_capture = favorites::capture_drain();
    let favorites_write = seasonal_capture_drain::Drain::new();
    let app = app.merge(auth_entry::router(
        favorites_capture.clone(),
        favorites_write.clone(),
    )?);
    let app = app.merge(showcase_admin::router());
    let app = app.merge(progression_timeline::legacy::router(
        config.clone(),
        cache.clone(),
    ));
    let app = if env::var("PROGRESSION_TIMELINE_API_UPSTREAM").as_deref() == Ok("web:3001")
        || env::var("RUST_PROGRESSION_TIMELINE_ENABLED").as_deref() == Ok("true")
    {
        app.merge(progression_timeline::router(config, cache))
    } else {
        app
    };
    let app = app.merge(security_contact::router());
    let app = app.merge(pageview::router());
    let fallback_ui = site_ui.as_ref().filter(|_| site_entry_enabled).cloned();
    let app = if let Some(state) = site_ui {
        let mut router = Router::new().route(
            "/_rust/arena/{version}/{name}",
            get(ui::asset)
                .options(http::options)
                .fallback(http::method_not_allowed),
        );
        if ui_enabled {
            router = router
                .route(
                    "/population/arena",
                    get(ui::page)
                        .options(http::options)
                        .fallback(http::method_not_allowed),
                )
                .route("/population/arena/", any(http::trailing));
            // With site entry on, all /average aliases use the Next-compatible
            // redirect below, including Arena (Axum prefers literal routes).
            if !site_entry_enabled {
                router = router
                    .route("/average/arena", any(ui::alias))
                    .route("/average/arena/", any(http::trailing));
            }
        }
        if about_enabled {
            router = router
                .route(
                    "/about",
                    get(ui::about)
                        .options(http::options)
                        .fallback(http::method_not_allowed),
                )
                .route("/about/", any(http::trailing));
        }
        if community_enabled {
            router = router
                .route(
                    "/community",
                    get(ui::community::page)
                        .options(http::options)
                        .fallback(http::method_not_allowed),
                )
                .route("/community/", any(http::trailing))
                .route(
                    "/_rust/client/community/{version}/community.js",
                    get(ui::community::asset)
                        .options(http::options)
                        .fallback(http::method_not_allowed),
                );
        }
        if leaderboard_ui {
            router = router
                .route(
                    "/leaderboard",
                    get(ui::leaderboard_page::page)
                        .options(http::options)
                        .fallback(http::method_not_allowed),
                )
                .route("/leaderboard/", any(http::trailing))
                .route(
                    "/_rust/client/leaderboard/{version}/leaderboard.js",
                    get(ui::leaderboard_page::asset)
                        .options(http::options)
                        .fallback(http::method_not_allowed),
                );
        }
        if compare_enabled {
            router = router
                .route(
                    "/compare",
                    get(ui::compare_page::page)
                        .options(http::options)
                        .fallback(http::method_not_allowed),
                )
                .route("/compare/", any(http::trailing))
                .route(
                    "/_rust/client/compare/{version}/compare.js",
                    get(ui::compare_page::script)
                        .options(http::options)
                        .fallback(http::method_not_allowed),
                )
                .route(
                    "/_rust/client/compare/{version}/compare.css",
                    get(ui::compare_page::style)
                        .options(http::options)
                        .fallback(http::method_not_allowed),
                );
        }
        if home_enabled {
            router = router
                .route(
                    "/",
                    get(ui::home_page::page)
                        .options(http::options)
                        .fallback(http::method_not_allowed),
                )
                .route(
                    "/_rust/client/header-search.js",
                    get(ui::home_page::header_search).fallback(http::method_not_allowed),
                )
                .route(
                    "/_rust/client/home/{version}/{name}",
                    get(ui::home_page::asset)
                        .options(http::options)
                        .fallback(http::method_not_allowed),
                );
        }
        if player_enabled {
            let handler = get(ui::player_page::page)
                .options(http::options)
                .fallback(http::method_not_allowed);
            router = router
                .route("/player/{aid}", handler.clone())
                .route("/player/{aid}/", any(http::trailing))
                .route("/player/{mode}/{aid}", handler)
                .route("/player/{mode}/{aid}/", any(http::trailing))
                .route(
                    "/_rust/client/player/{version}/{name}",
                    get(ui::player_page::asset)
                        .options(http::options)
                        .fallback(http::method_not_allowed),
                );
        }
        if population_enabled {
            let default_page = get(ui::population_page::default_page)
                .options(http::options)
                .fallback(http::method_not_allowed);
            let mode_page = get(ui::population_page::mode_page)
                .options(http::options)
                .fallback(http::method_not_allowed);
            router = router
                .route("/population", default_page.clone())
                .route("/population/", any(http::trailing))
                .route("/population/{mode}", mode_page.clone())
                .route("/population/{mode}/", any(http::trailing))
                .route(
                    "/_rust/client/population/{version}/{name}",
                    get(ui::population_page::asset)
                        .options(http::options)
                        .fallback(http::method_not_allowed),
                );
            if !site_entry_enabled {
                router = router
                    .route("/average", default_page)
                    .route("/average/", any(http::trailing))
                    .route("/average/{mode}", mode_page)
                    .route("/average/{mode}/", any(http::trailing));
            }
        }
        if account_enabled {
            router = router
                .route(
                    "/profile",
                    get(ui::account_page::page)
                        .options(http::options)
                        .fallback(http::method_not_allowed),
                )
                .route("/profile/", any(http::trailing))
                .route(
                    "/_rust/client/account/{version}/account.js",
                    get(ui::account_page::asset)
                        .options(http::options)
                        .fallback(http::method_not_allowed),
                );
        }
        if support_enabled {
            router = router
                .route(
                    "/support",
                    get(ui::support_page::page)
                        .options(http::options)
                        .fallback(http::method_not_allowed),
                )
                .route("/support/", any(http::trailing))
                .route(
                    "/_rust/client/support/{version}/support.js",
                    get(ui::support_page::asset)
                        .options(http::options)
                        .fallback(http::method_not_allowed),
                );
        }
        if admin_enabled {
            router = router
                .route(
                    "/admin",
                    get(ui::admin_page::page)
                        .options(http::options)
                        .fallback(http::method_not_allowed),
                )
                .route(
                    "/_rust/client/admin/{version}/admin.js",
                    get(ui::admin_page::asset)
                        .options(http::options)
                        .fallback(http::method_not_allowed),
                );
        }
        if site_entry_enabled {
            router = router
                .route("/favicon.ico", get(ui::site_entry::brand_asset))
                .route("/icon.svg", get(ui::site_entry::brand_asset))
                .route("/tarkovstats-logo.svg", get(ui::site_entry::brand_asset))
                .route("/header-icons.svg", get(ui::site_entry::brand_asset))
                .route("/untar-perks-v1.webp", get(ui::site_entry::brand_asset))
                .route("/average", any(ui::site_entry::average_alias))
                .route("/average/", any(http::trailing))
                .route("/average/{mode}", any(ui::site_entry::average_alias))
                .route("/average/{mode}/", any(http::trailing))
                .route("/admin/", any(http::trailing));
        }
        app.merge(router.with_state(state))
    } else {
        app
    };
    let app = app
        .merge(support_content::router())
        .merge(portrait)
        .merge(nickname_history::router());
    let app = app.merge(admin_data_audit::router());
    let app = app
        .merge(admin_traffic::router())
        .merge(admin_traffic::health::router());
    let app = app.merge(tracked_pve_http::router());
    let app = app.merge(operator_profile_sync::router());
    let app = app.merge(seasonal_operator::router());
    let app = app.merge(seasonal_ban::router());
    let app = app.merge(seasonal_scanner_run::router());
    let app = app.merge(seasonal_manual_capture::router());
    let app = app.merge(seasonal_refresh_http::router());
    let app = app.merge(achievement_tempo::admin_router());
    let app = app.merge(axis_history::router());
    let app = app.merge(axis_player_route::router());
    let app = app.merge(axis_editors::router());
    let app = app.merge(axis_ocr_context::router());
    #[cfg(all(feature = "axis-ocr-onnx", feature = "axis-ocr-vips"))]
    let app = app.merge(axis_submission_http::router());
    // Mount the document fallback only after all HTTP routes are merged.
    let app = if let Some(ui) = fallback_ui {
        app.fallback(move |request| ui::site_entry::missing(ui.clone(), request))
    } else {
        app
    };
    let app = http::secure(app);
    let bind = env::var("RUST_API_BIND").unwrap_or_else(|_| "127.0.0.1:3001".into());
    let listener = tokio::net::TcpListener::bind(bind).await?;
    log_json(&json!({"event":"rust_api_ready","address":listener.local_addr()?.to_string()}));
    let signal_worker = worker.clone();
    let signal_seasonal = seasonal_drain.clone();
    let signal_persistent = persistent_drain.clone();
    let signal_arena = arena_drain.clone();
    let signal_favorites_capture = favorites_capture.clone();
    let signal_favorites_write = favorites_write.clone();
    axum::serve(listener, app)
        .with_graceful_shutdown(async move {
            shutdown_signal().await;
            for drain in [
                signal_seasonal,
                signal_persistent,
                signal_arena,
                signal_favorites_capture,
            ]
            .into_iter()
            .flatten()
            {
                drain.close();
            }
            signal_favorites_write.close();
            signal_worker.shutdown();
        })
        .await?;
    let (
        seasonal_done,
        persistent_done,
        arena_done,
        favorites_capture_done,
        favorites_write_done,
        cache_done,
    ) = tokio::join!(
        flush_profile_capture(seasonal_drain, "seasonal_capture_drain_v1"),
        flush_profile_capture(persistent_drain, "persistent_profile_capture_drain_v1"),
        flush_profile_capture(arena_drain, "arena_profile_write_drain_v1"),
        flush_profile_capture(favorites_capture, "favorites_stats_capture_drain_v1"),
        flush_profile_capture(Some(favorites_write), "favorites_account_write_drain_v1"),
        flush_statistics_cache(&shutdown_storage),
    );
    worker.stop().await;
    if seasonal_done
        && persistent_done
        && arena_done
        && favorites_capture_done
        && favorites_write_done
        && cache_done
    {
        Ok(())
    } else {
        Err("Rust write drain did not complete".into())
    }
}

async fn flush_profile_capture(drain: Option<seasonal_capture_drain::Drain>, event: &str) -> bool {
    let Some(drain) = drain else { return true };
    match tokio::time::timeout(std::time::Duration::from_secs(3), drain.wait()).await {
        Ok(incomplete) => {
            log_json(&json!({"event":event,"drained":true,"incomplete":incomplete}));
            true
        }
        Err(_) => {
            log_json(&json!({"event":event,"drained":false}));
            false
        }
    }
}
async fn flush_statistics_cache(storage: &storage::Storage) -> bool {
    use storage::CacheWriteSealError;
    match tokio::time::timeout(
        std::time::Duration::from_secs(3),
        storage.seal_cache_writes(),
    )
    .await
    {
        Ok(Ok(receipt)) => {
            log_json(&json!({"event":"statistics_cache_drain_v1","drained":true,
                "accepted":receipt.accepted,"incomplete":0,"writerClosed":true}));
            true
        }
        Ok(Err(CacheWriteSealError::Incomplete {
            accepted,
            finished,
            failed,
            writer_closed,
        })) => {
            let closed = writer_closed && accepted == finished;
            log_json(
                &json!({"event":"statistics_cache_drain_v1","drained":closed,
                "accepted":accepted,"finished":finished,"incomplete":failed,"writerClosed":writer_closed}),
            );
            closed
        }
        Ok(Err(CacheWriteSealError::ActorUnavailable)) | Err(_) => {
            log_json(&json!({"event":"statistics_cache_drain_v1","drained":false}));
            false
        }
    }
}
mod operator_status;

fn ui_selector(name: &str) -> Result<bool, Box<dyn std::error::Error>> {
    match env::var(name).as_deref() {
        Err(_) | Ok("") | Ok("web:3000") => Ok(false),
        Ok("web:3001") => Ok(true),
        _ => Err(format!("{name} must be web:3000 or web:3001").into()),
    }
}
mod axis_standings;
mod axis_standings_sync;

async fn shutdown_signal() {
    #[cfg(unix)]
    {
        let mut terminate =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
                .expect("SIGTERM handler");
        tokio::select! {_=tokio::signal::ctrl_c()=>{},_=terminate.recv()=>{}}
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}

mod admin_access;
mod admin_data_audit;
mod admin_data_freshness;
mod admin_health;
mod admin_moderation;
mod admin_traffic;
mod auth_callback;
mod auth_entry;
mod auth_me;
mod favorites;
