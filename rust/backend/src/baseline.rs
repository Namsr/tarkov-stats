use crate::{
    arena,
    cache::Cache,
    config, http,
    persistent::{self, PersistentResponse},
    storage::Storage,
};
use axum::{
    Router,
    extract::{RawQuery, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{any, get},
};
use serde_json::{Value, json};
use std::{
    sync::{Arc, Mutex},
    time::Instant,
};

struct Baseline {
    cache: Cache,
    storage: Storage,
    trusted_header: String,
    limiter: Mutex<arena::Limiter>,
}

pub fn router(cache: Cache, storage: Storage) -> Router {
    Router::new()
        .route(
            "/api/baseline",
            get(baseline)
                .options(http::options)
                .fallback(http::method_not_allowed),
        )
        .route("/api/baseline/", any(http::trailing))
        .with_state(Arc::new(Baseline {
            cache,
            storage,
            trusted_header: config::trusted_ip_header(
                std::env::var("TRUSTED_IP_HEADER").ok().as_deref(),
            ),
            limiter: Mutex::default(),
        }))
}

// Reject missing schemas (worker null), malformed frames and malformed
// durable entries. The standalone Rust path never asks Node to initialize a DB.
pub fn valid(value: &Value) -> bool {
    let Some(n) = value["n"].as_u64() else {
        return false;
    };
    let Some(metrics) = value["metrics"].as_object() else {
        return false;
    };
    let names = [
        "pmc_survival_rate",
        "pmc_kd_ratio",
        "pmc_kills_per_raid",
        "longest_win_streak",
    ];
    value.as_object().is_some_and(|v| v.len() == 2)
        && metrics.len() == names.len()
        && names.iter().all(|name| {
            let Some(row) = metrics.get(*name).and_then(Value::as_object) else {
                return false;
            };
            row.len() == 3
                && row
                    .get("n")
                    .and_then(Value::as_u64)
                    .is_some_and(|count| count <= n)
                && ["mean", "std"].iter().all(|k| {
                    row.get(*k)
                        .and_then(Value::as_f64)
                        .is_some_and(|v| v.is_finite() && v >= 0.0)
                })
        })
}

async fn baseline(
    State(service): State<Arc<Baseline>>,
    RawQuery(raw): RawQuery,
    headers: HeaderMap,
) -> Response {
    let started = Instant::now();
    let now = crate::now_ms();
    let ip = headers
        .get(&service.trusted_header)
        .and_then(|v| v.to_str().ok())
        .map(config::trim)
        .filter(|v| !v.is_empty() && v.len() <= 128)
        .unwrap_or("unknown");
    let response = if service.limiter.lock().unwrap().allow_max(ip, now, 30) {
        service.load(raw.as_deref().unwrap_or(""), now).await
    } else {
        PersistentResponse::error(429, "Rate limit exceeded", false, false, None, None)
    };
    persistent::record_event(
        &service.storage,
        "baseline",
        &response,
        &headers,
        started.elapsed().as_millis() as u64,
    );
    response.into_response()
}

impl Baseline {
    async fn load(&self, raw: &str, now: i64) -> PersistentResponse {
        let query = config::query(raw);
        let param = |name: &str| query.get(name).map(String::as_str);
        let mode = param("mode").unwrap_or("regular");
        if !matches!(mode, "regular" | "pve" | "arena") {
            return PersistentResponse::error(400, "Invalid game mode", false, false, None, None);
        }
        let (Ok(min), Ok(max)) = (
            persistent::range(param("minHours")),
            persistent::range(param("maxHours")),
        ) else {
            return PersistentResponse::error(
                400,
                "Invalid playtime range",
                false,
                false,
                Some(mode.into()),
                None,
            );
        };
        let key = persistent::json_key(&json!(["baseline", mode, min, max]));
        let job = json!({"kind":"baseline","mode":mode,"args":[min,max]});
        match self.cache.load(key.clone(), key, job, now).await {
            Ok(info) => PersistentResponse {
                status: StatusCode::OK,
                headers: persistent::statistics_cache_headers(info.stale, info.generated_at),
                mode: Some(mode.into()),
                body: info.value,
                source: None,
                cache: Some(info.cache),
                averages_ms: info.phases.map(|(queue, worker)| queue + worker),
                phases: info.phases,
                outcome: "success",
            },
            Err(error) => {
                let status = if error.reason == "calculation_error" {
                    500
                } else {
                    503
                };
                PersistentResponse::error(
                    status,
                    "Failed to compute baseline",
                    false,
                    true,
                    Some(mode.into()),
                    None,
                )
            }
        }
    }
}
