pub mod achievements;
pub mod arena;
mod arena_capture;
mod arena_cohort;
mod arena_collector;
mod arena_feed;
mod arena_normalized_writer;
mod arena_queue;
mod arena_repair;
mod arena_wire;
mod axis_stats;
mod cache;
mod compute;
mod config;
mod home_coverage;
mod http;
mod mastery_reference;
mod operator_profile_sync;
mod persistent;
mod progression;
mod progression_aggregates;
mod progression_timeline;
mod pve_collector;
mod pve_feed;
mod pve_queue;
mod pve_seed;
pub mod reference;
mod seasonal_ban;
mod seasonal_capture;
mod seasonal_collector;
mod seasonal_enrichment;
mod seasonal_feed;
mod seasonal_lifecycle;
mod seasonal_linked;
mod seasonal_manual_capture;
mod seasonal_operator;
mod seasonal_population;
mod seasonal_portrait;
mod seasonal_queue;
mod seasonal_reader;
mod seasonal_refresh_http;
mod seasonal_refresh_state;
mod seasonal_scanner_prep;
mod seasonal_scanner_run;
mod seasonal_wire;
mod showcase;
mod snapshot_capture;
mod snapshot_normalization;
mod snapshot_upstream;
mod storage;
mod stored_profile_publication;
mod tarkov_profile_parser;
mod tarkov_xp_reference;
mod tracked_profile_sync;
mod tracked_pve_http;
mod ui;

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
fn main() {
    if env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("sync-weapon-mastery")) {
        std::process::exit(mastery_reference::run());
    }
    if env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("render-seasonal-enriched")) {
        std::process::exit(seasonal_enrichment::run());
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
    if let Err(error) = serve() {
        eprintln!("Rust API failed: {error}");
        std::process::exit(1)
    }
}
#[tokio::main(flavor = "multi_thread", worker_threads = 2)]
async fn serve() -> Result<(), Box<dyn std::error::Error>> {
    let ui_enabled = ui_selector("ARENA_UI_UPSTREAM")?;
    let worker = compute::Worker::start().map_err(std::io::Error::other)?;
    let storage = storage::Storage::start();
    let config = config::Config::from_env();
    let showcase = showcase::Showcase::start(config.clone());
    let progression = progression::ProgressionService::new(storage.clone(), config.clone());
    let cache = cache::Cache::new(storage.clone(), worker.clone());
    let reference = reference::Reference::new(storage.clone()).map_err(std::io::Error::other)?;
    let achievements =
        achievements::AchievementsService::new(cache.clone(), storage.clone(), reference);
    let arena = arena::ArenaService::new(cache.clone(), storage.clone());
    let persistent =
        persistent::PersistentService::new(cache.clone(), storage.clone(), arena.clone());
    let arena_ui = if ui_enabled {
        Some(ui::Ui::start(arena.clone(), &config).map_err(std::io::Error::other)?)
    } else {
        None
    };
    let state = Arc::new(http::App {
        config: config.clone(),
        cache: cache.clone(),
        storage,
    });
    let app = Router::new()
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
                .with_state(persistent),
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
                .with_state(showcase),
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
        );
    let app = app.merge(
        Router::new()
            .route(
                "/api/average/achievements",
                get(achievements::get)
                    .options(http::options)
                    .fallback(http::method_not_allowed),
            )
            .route("/api/average/achievements/", any(http::trailing))
            .with_state(achievements),
    );
    let app = if ui_selector("ARENA_COHORT_API_UPSTREAM")? {
        app.merge(arena_cohort::router(state))
    } else {
        app
    };
    let app = if env::var("HOME_COVERAGE_API_UPSTREAM").as_deref() == Ok("web:3001") {
        app.merge(home_coverage::router())
    } else {
        app
    };
    let app = if env::var("PROGRESSION_TIMELINE_API_UPSTREAM").as_deref() == Ok("web:3001")
        || env::var("RUST_PROGRESSION_TIMELINE_ENABLED").as_deref() == Ok("true")
    {
        app.merge(progression_timeline::router(config, cache))
    } else {
        app
    };
    let app = if let Some(state) = arena_ui {
        app.merge(
            Router::new()
                .route(
                    "/population/arena",
                    get(ui::page)
                        .options(http::options)
                        .fallback(http::method_not_allowed),
                )
                .route("/population/arena/", any(http::trailing))
                .route("/average/arena", any(ui::alias))
                .route("/average/arena/", any(http::trailing))
                .route(
                    "/_rust/arena/{version}/{name}",
                    get(ui::asset)
                        .options(http::options)
                        .fallback(http::method_not_allowed),
                )
                .with_state(state),
        )
    } else {
        app
    };
    let app = http::secure(
        app.merge(tracked_pve_http::router())
            .merge(operator_profile_sync::router())
            .merge(seasonal_operator::router())
            .merge(seasonal_ban::router())
            .merge(seasonal_scanner_run::router())
            .merge(seasonal_manual_capture::router())
            .merge(seasonal_refresh_http::router()),
    );
    let bind = env::var("RUST_API_BIND").unwrap_or_else(|_| "127.0.0.1:3001".into());
    let listener = tokio::net::TcpListener::bind(bind).await?;
    log_json(&json!({"event":"rust_api_ready","address":listener.local_addr()?.to_string()}));
    let signal_worker = worker.clone();
    axum::serve(listener, app)
        .with_graceful_shutdown(async move {
            shutdown_signal().await;
            signal_worker.shutdown();
        })
        .await?;
    worker.stop().await;
    Ok(())
}
fn ui_selector(name: &str) -> Result<bool, Box<dyn std::error::Error>> {
    match env::var(name).as_deref() {
        Err(_) | Ok("") | Ok("web:3000") => Ok(false),
        Ok("web:3001") => Ok(true),
        _ => Err(format!("{name} must be web:3000 or web:3001").into()),
    }
}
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
