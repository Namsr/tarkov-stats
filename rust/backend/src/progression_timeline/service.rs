use super::{TimelineRequest, encoding, full, parse, series, storage};
use crate::{
    cache::{Cache, Loaded},
    compute::{Computed, Failure},
    config::Config,
    http as runtime_http,
};
use axum::{
    Json, Router,
    body::{Body, Bytes},
    extract::{RawQuery, State},
    http::{HeaderMap, HeaderValue, StatusCode},
    response::{IntoResponse, Response},
    routing::{any, get},
};
use rusqlite::{Connection, OpenFlags};
use serde_json::{Value, json};
use std::{
    env,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::sync::{Mutex, Semaphore};

const HOME_CACHE_VERSION: &str = "progression-timeline-home-v2";
const CACHE_VERSION: &str = "progression-timeline-v3";
const CACHE_TTL_MS: f64 = 18_000_000.0;
const PATH: &str = "/api/progression/timeline";

#[derive(Clone)]
struct App {
    config: Config,
    cache: Cache,
    database_path: Arc<str>,
    revision_db: Arc<Mutex<Option<Connection>>>,
    home_db: Arc<Mutex<Option<Connection>>>,
    timeline_db: Arc<Mutex<Option<Connection>>>,
    pending: Arc<Semaphore>,
    full_pending: Arc<Semaphore>,
    home_assembly: Arc<Semaphore>,
    full_assembly: Arc<Semaphore>,
    brotli: Arc<Semaphore>,
    compressed: Arc<encoding::CompressedBodies>,
}

pub fn router(config: Config, cache: Cache) -> Router {
    let path = ["PROGRESSION_SQLITE_PATH", "PROGRESSION_DB_PATH"]
        .into_iter()
        .find_map(|name| env::var(name).ok().filter(|value| !value.is_empty()))
        .unwrap_or_else(|| "/data/progression.db".into());
    Router::new()
        .route(
            PATH,
            get(get_timeline)
                .options(runtime_http::options)
                .fallback(runtime_http::method_not_allowed),
        )
        .route("/api/progression/timeline/", any(runtime_http::trailing))
        .with_state(App {
            config,
            cache,
            database_path: path.into(),
            revision_db: Arc::new(Mutex::new(None)),
            home_db: Arc::new(Mutex::new(None)),
            timeline_db: Arc::new(Mutex::new(None)),
            // Compact requests can borrow the whole original queue; a full
            // burst cannot use the last eight places or the compact assembly slots.
            pending: Arc::new(Semaphore::new(32)),
            full_pending: Arc::new(Semaphore::new(24)),
            home_assembly: Arc::new(Semaphore::new(2)),
            full_assembly: Arc::new(Semaphore::new(2)),
            brotli: Arc::new(Semaphore::new(2)),
            compressed: Arc::default(),
        })
}

fn unavailable(error: impl ToString) -> Failure {
    Failure {
        reason: "timeline_unavailable",
        message: error.to_string(),
    }
}

fn query_failure(error: rusqlite::Error) -> Failure {
    let message = error.to_string();
    let reason = if message.contains("no such table") || message.contains("no such column") {
        "timeline_unavailable"
    } else {
        "timeline_query"
    };
    Failure { reason, message }
}

async fn read<T: Send + 'static>(
    slot: Arc<Mutex<Option<Connection>>>,
    path: Arc<str>,
    query: impl FnOnce(&mut Connection) -> rusqlite::Result<T> + Send + 'static,
) -> Result<T, Failure> {
    let mut slot = slot.lock_owned().await;
    tokio::task::spawn_blocking(move || {
        if slot.is_none() {
            let db = Connection::open_with_flags(
                path.as_ref(),
                OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
            )
            .map_err(unavailable)?;
            db.busy_timeout(Duration::from_millis(250))
                .map_err(unavailable)?;
            *slot = Some(db);
        }
        match query(slot.as_mut().expect("open database")) {
            Ok(value) => Ok(value),
            Err(error) => {
                // A subsequent request may follow an on-disk replacement or repair.
                *slot = None;
                Err(query_failure(error))
            }
        }
    })
    .await
    .map_err(unavailable)?
}

enum Input {
    Full(Box<storage::Source>),
    Home(storage::HomeSource),
}

async fn compute(
    app: App,
    request: TimelineRequest,
    expected: storage::Revisions,
) -> Result<Computed, Failure> {
    let queued = Instant::now();
    let full_pending = (!request.home)
        .then(|| app.full_pending.clone().try_acquire_owned())
        .transpose()
        .map_err(unavailable)?;
    let pending = app
        .pending
        .clone()
        .try_acquire_owned()
        .map_err(unavailable)?;
    let starts_at = if request.mode == "seasonal" {
        app.config.cycle_starts_at(&request.cycle)
    } else {
        None
    };
    let assembly = if request.home {
        &app.home_assembly
    } else {
        &app.full_assembly
    }
    .clone()
    .acquire_owned()
    .await
    .map_err(unavailable)?;
    let started = Instant::now();
    let identity = request.clone();
    // Home and full reads use separate, lazily opened read-only connections.
    // A long full query cannot hold the SQLite slot reserved for compact views.
    let connection = if request.home {
        app.home_db
    } else {
        app.timeline_db
    };
    let result = read(connection, app.database_path, move |db| {
        let tx = db.transaction()?;
        if storage::revisions(&tx, &identity)? != expected {
            return Ok(Err(Failure {
                reason: "timeline_revision",
                message: "Timeline revision changed".into(),
            }));
        }
        let source = if identity.home {
            storage::home(&tx, &identity)?.map(Input::Home)
        } else {
            storage::read(&tx, &identity)?.map(|source| Input::Full(Box::new(source)))
        };
        tx.commit()?;
        Ok(source.ok_or_else(|| Failure {
            reason: "timeline_not_found",
            message: "Progression profile not found".into(),
        }))
    })
    .await??;

    // Release the database connection before gzip decode, JSON assembly and risk calculations.
    // The blocking task owns both permits, even if the request times out while it runs.
    tokio::task::spawn_blocking(move || {
        let _permits = (assembly, pending, full_pending);
        let timeline = match result {
            Input::Home(source) => super::home(&request, &source),
            Input::Full(source) => full(&request, &source, starts_at).ok_or_else(|| Failure {
                reason: "timeline_query",
                message: "Invalid timeline details".into(),
            })?,
        };
        Ok(Computed {
            value: json!({"status":"ready","timeline":timeline}),
            queue_ms: started.duration_since(queued).as_millis() as u64,
            worker_ms: started.elapsed().as_millis() as u64,
        })
    })
    .await
    .map_err(unavailable)?
}

fn valid(value: &Value, request: &TimelineRequest) -> bool {
    let timeline = &value["timeline"];
    let identity = &timeline["identity"];
    value["status"].as_str() == Some("ready")
        && identity["mode"].as_str() == Some(request.mode.as_str())
        && identity["cycleId"].as_str() == Some(request.cycle.as_str())
        && identity["aid"].as_u64() == Some(request.aid)
        && timeline["metrics"].is_object()
        && if request.home {
            timeline["metrics"].as_object().is_some_and(|metrics| {
                metrics.iter().all(|(name, series)| {
                    series::home_metrics(&request.mode).contains(&name.as_str())
                        && series["overall"].is_array()
                        && series["player"].is_array()
                })
            })
        } else {
            timeline["history"].is_object()
                && timeline["risk"].is_object()
                && timeline["longTerm"].is_object()
        }
}

fn error(status: StatusCode, message: &str) -> Response {
    (
        status,
        [("cache-control", "no-store")],
        Json(json!({ "error": message })),
    )
        .into_response()
}

fn failure_response(reason: &str) -> Option<Response> {
    match reason {
        "timeline_not_found" => Some(error(
            StatusCode::NOT_FOUND,
            "Progression profile not found",
        )),
        "timeline_unavailable" | "compute_timeout" | "response_timeout" => Some(error(
            StatusCode::SERVICE_UNAVAILABLE,
            "Progression unavailable",
        )),
        _ => None,
    }
}

fn prepare_wire(value: &Value) -> Value {
    Value::String(
        String::from_utf8(encoding::json_bytes(&value["timeline"])).expect("timeline JSON UTF-8"),
    )
}

async fn response(
    loaded: Loaded<Arc<Value>>,
    headers: &HeaderMap,
    app: &App,
    full: bool,
) -> Response {
    let offered = encoding::prefers_brotli(headers);
    let memo = (full && offered).then_some(&app.compressed);
    let (bytes, compressed) = if let Some(bytes) = memo.and_then(|cache| cache.get(&loaded.value)) {
        (bytes, true)
    } else {
        let Some(wire) = loaded.value.as_str() else {
            return error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Failed to query progression timeline",
            );
        };
        let bytes = Bytes::copy_from_slice(wire.as_bytes());
        if bytes.len() < encoding::MIN_BYTES || !offered {
            (bytes, false)
        } else {
            let permit = app
                .brotli
                .clone()
                .acquire_owned()
                .await
                .expect("open Brotli queue");
            if let Some(encoded) = memo.and_then(|cache| cache.get(&loaded.value)) {
                (encoded, true)
            } else {
                let input = bytes.clone();
                let owner = memo.map(|cache| (cache.clone(), loaded.value.clone()));
                match tokio::task::spawn_blocking(move || -> std::io::Result<_> {
                    let _permit = permit;
                    let encoded = Bytes::from(encoding::compress(&input)?.into_boxed_slice());
                    if let Some((cache, payload)) = owner {
                        cache.put(&payload, encoded.clone());
                    }
                    Ok(encoded)
                })
                .await
                {
                    Ok(Ok(encoded)) => (encoded, true),
                    _ => (bytes, false),
                }
            }
        }
    };
    let mut response = Response::new(Body::from(bytes));
    let headers = response.headers_mut();
    headers.insert("cache-control", HeaderValue::from_static("no-store"));
    headers.insert("vary", HeaderValue::from_static("Accept-Encoding"));
    headers.insert("content-type", HeaderValue::from_static("application/json"));
    if compressed {
        headers.insert("content-encoding", HeaderValue::from_static("br"));
    }
    headers.insert(
        "x-statistics-stale",
        HeaderValue::from_static(if loaded.stale { "1" } else { "0" }),
    );
    headers.insert(
        "x-statistics-generated-at",
        HeaderValue::from_str(&loaded.generated_at.to_string()).expect("finite timestamp"),
    );
    if loaded.stale {
        headers.insert("retry-after", HeaderValue::from_static("5"));
    }
    response
}

async fn get_timeline(
    State(app): State<App>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Response {
    let Some(request) = query.as_deref().and_then(parse) else {
        return error(
            StatusCode::BAD_REQUEST,
            "Invalid progression timeline request",
        );
    };
    if request.mode == "seasonal" && !app.config.readable(&request.cycle, crate::now_ms()) {
        return error(StatusCode::NOT_FOUND, "Seasonal progression unavailable");
    }
    let version = if request.home {
        HOME_CACHE_VERSION
    } else {
        CACHE_VERSION
    };
    let fallback = serde_json::to_string(&(version, &request.mode, &request.cycle, request.aid))
        .expect("cache identity JSON");
    for _ in 0..3 {
        let identity = request.clone();
        let revisions = read(
            app.revision_db.clone(),
            app.database_path.clone(),
            move |db| storage::revisions(db, &identity),
        )
        .await
        .unwrap_or_default();
        let key = serde_json::to_string(&(
            version,
            &request.mode,
            &request.cycle,
            request.aid,
            revisions.personal,
            revisions.population,
        ))
        .expect("cache revision JSON");
        let accepted = request.clone();
        let loaded = app
            .cache
            .load_shared_prepared(
                key,
                fallback.clone(),
                crate::now_ms(),
                CACHE_TTL_MS,
                move |value, _| valid(value, &accepted),
                Some(prepare_wire),
                {
                    let app = app.clone();
                    let request = request.clone();
                    async move { compute(app, request, revisions).await }
                },
            )
            .await;
        match loaded {
            Ok(loaded) => return response(loaded, &headers, &app, !request.home).await,
            Err(failure) if failure.reason == "timeline_revision" => continue,
            Err(failure) => {
                if let Some(reply) = failure_response(failure.reason) {
                    return reply;
                }
                eprintln!("progression timeline query failed: {}", failure.message);
                break;
            }
        }
    }
    error(
        StatusCode::INTERNAL_SERVER_ERROR,
        "Failed to query progression timeline",
    )
}

#[cfg(test)]
mod failure_tests {
    use super::*;
    #[test]
    fn cold_response_timeout_is_service_unavailable() {
        for reason in [
            "response_timeout",
            "compute_timeout",
            "timeline_unavailable",
        ] {
            let response = failure_response(reason).unwrap();
            assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
            assert_eq!(response.headers()["cache-control"], "no-store");
        }
        assert_eq!(
            failure_response("timeline_not_found").unwrap().status(),
            StatusCode::NOT_FOUND
        );
        assert!(failure_response("timeline_revision").is_none());
        assert!(failure_response("unexpected").is_none());
    }
}
