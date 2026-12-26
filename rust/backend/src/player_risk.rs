//! Read-only public risk polling. This is separate from the background writer.
mod storage;
use crate::{arena, config, http};
use axum::{
    Json, Router,
    extract::{RawQuery, State},
    http::{HeaderMap, HeaderValue, StatusCode},
    response::{IntoResponse, Response},
    routing::{any, get},
};
use serde_json::{Value, json};
use std::{
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
pub(crate) use storage::{read_pve_profile, read_regular_profile, read_seasonal_profile};
use tokio::sync::Semaphore;

struct Service {
    config: config::Config,
    trusted_header: String,
    limiter: Mutex<arena::Limiter>,
    reads: Arc<Semaphore>,
}
pub fn router(config: config::Config) -> Router {
    Router::new()
        .route(
            "/api/player/risk",
            get(poll)
                .options(http::options)
                .fallback(http::method_not_allowed),
        )
        .route("/api/player/risk/", any(http::trailing))
        .with_state(Arc::new(Service {
            config,
            trusted_header: config::trusted_ip_header(
                std::env::var("TRUSTED_IP_HEADER").ok().as_deref(),
            ),
            limiter: Mutex::default(),
            reads: Arc::new(Semaphore::new(4)),
        }))
}

async fn poll(
    State(service): State<Arc<Service>>,
    RawQuery(raw): RawQuery,
    headers: HeaderMap,
) -> Response {
    let started = Instant::now();
    let now = crate::now_ms();
    let query = config::query(raw.as_deref().unwrap_or(""));
    let get = |key: &str| query.get(key).map(String::as_str);
    let mode = get("mode").filter(|s| !s.is_empty()).unwrap_or("regular");
    let valid_mode = matches!(mode, "regular" | "pve" | "seasonal" | "arena");
    let respond = |body: Value,
                   status: StatusCode,
                   risk_status: Option<&'static str>,
                   read_ms: u64,
                   profile_ms: u64| {
        let elapsed = started.elapsed().as_millis() as u64;
        let mut event = json!({"event":"request_timing_v1","at":crate::now_ms(),"pid":std::process::id(),"entry":"api","operation":"player_risk","status":status.as_u16(),"store_read_ms":read_ms,"profile_ms":profile_ms,"total_ms":elapsed});
        if valid_mode {
            event["mode"] = json!(mode);
        }
        if elapsed >= 1000 {
            event["slow"] = json!(true);
        }
        let mut response = (status, Json(body)).into_response();
        let out = response.headers_mut();
        out.insert("cache-control", HeaderValue::from_static("no-store"));
        let mut timing = String::new();
        if profile_ms > 0 {
            timing.push_str(&format!("profile;dur={profile_ms}, "));
        }
        if read_ms > 0 {
            timing.push_str(&format!("storeread;dur={read_ms}, "));
        }
        out.insert(
            "server-timing",
            HeaderValue::from_str(&format!("{timing}total;dur={elapsed}")).unwrap(),
        );
        if let Some(code) = risk_status {
            out.insert("x-risk-status", HeaderValue::from_static(code));
            event["risk_status"] = json!(code);
        }
        let outcome = match risk_status {
            Some(code @ ("snapshot_read_error" | "read_error")) => {
                event["failure_stage"] = json!("storage");
                event["error_code"] = json!(format!("player_risk_{code}"));
                "error"
            }
            _ if status == StatusCode::TOO_MANY_REQUESTS => "rate_limited",
            _ if status.is_client_error() => "invalid",
            _ => "success",
        };
        event["outcome"] = json!(outcome);
        crate::log_json(&event);
        response
    };
    let error = |status, message: &str| respond(json!({"error":message}), status, None, 0, 0);
    let ip = headers
        .get(&service.trusted_header)
        .and_then(|v| v.to_str().ok())
        .map(config::trim)
        .filter(|v| !v.is_empty() && v.len() <= 128)
        .unwrap_or("unknown");
    if !service.limiter.lock().unwrap().allow_max(ip, now, 30) {
        return error(StatusCode::TOO_MANY_REQUESTS, "Rate limit exceeded");
    }
    let Some(aid) = get("aid").and_then(config::player_id) else {
        return error(StatusCode::BAD_REQUEST, "Invalid account ID");
    };
    if !valid_mode {
        return error(StatusCode::BAD_REQUEST, "Invalid game mode");
    }
    let bad_cycle = || error(StatusCode::BAD_REQUEST, "Invalid or missing cycle");
    let cycle = match get("cycle") {
        None | Some("") if mode != "seasonal" => "persistent".to_owned(),
        value => match value.and_then(config::cycle) {
            Some(cycle) if (mode == "seasonal") != (cycle == "persistent") => cycle,
            _ => return bad_cycle(),
        },
    };
    if mode == "seasonal" {
        let Some(active) = service
            .config
            .cycle
            .as_ref()
            .filter(|id| service.config.readable(id, now))
        else {
            return error(StatusCode::NOT_FOUND, "Seasonal risk unavailable");
        };
        if active != &cycle && !service.config.readable(&cycle, now) {
            return bad_cycle();
        }
    }
    let identity = json!({"aid":aid,"mode":mode,"cycleId":cycle});
    let started_read = Instant::now();
    // Let ordinary bursts share the four read slots instead of answering
    // "missing" for every poll beyond the fourth. Bound the queue wait too.
    let permit = tokio::time::timeout(
        Duration::from_millis(250),
        service.reads.clone().acquire_owned(),
    )
    .await;
    let (risk, profile_ms) = if let Ok(Ok(permit)) = permit {
        let mode = mode.to_owned();
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            let mut profile_ms = 0;
            (
                storage::read(aid, &mode, &cycle, &mut profile_ms),
                profile_ms,
            )
        })
        .await
        .unwrap_or((Err("read_error"), 0))
    } else {
        (Err("read_error"), 0)
    };
    let read_ms = (started_read.elapsed().as_millis() as u64).saturating_sub(profile_ms);
    let code = risk.as_ref().err().copied().unwrap_or("ready");
    respond(
        json!({"identity":identity,"risk":risk.ok()}),
        StatusCode::OK,
        Some(code),
        read_ms,
        profile_ms,
    )
}
