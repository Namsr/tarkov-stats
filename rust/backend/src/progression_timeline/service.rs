use super::{TimelineRequest, encoding, full, home, parse, storage};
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
    sync::{Arc, Mutex as SyncMutex},
    time::{Duration, Instant},
};
use tokio::sync::{Mutex, Semaphore};

const CACHE_VERSION: &str = "progression-timeline-v2";
const CACHE_TTL_MS: f64 = 18_000_000.0;
const PATH: &str = "/api/progression/timeline";

#[derive(Clone)]
struct App {
    config: Config,
    cache: Cache,
    database_path: Arc<str>,
    revision_db: Arc<Mutex<Option<Connection>>>,
    timeline_db: Arc<Mutex<Option<Connection>>>,
    pending: Arc<Semaphore>,
    brotli: Arc<Semaphore>,
    brotli_cache: Arc<SyncMutex<encoding::BrotliCache>>,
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
            timeline_db: Arc::new(Mutex::new(None)),
            pending: Arc::new(Semaphore::new(32)),
            brotli: Arc::new(Semaphore::new(2)),
            brotli_cache: Arc::default(),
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

async fn compute(
    app: App,
    request: TimelineRequest,
    expected: storage::Revisions,
) -> Result<Computed, Failure> {
    let queued = Instant::now();
    let _permit = app
        .pending
        .clone()
        .try_acquire_owned()
        .map_err(unavailable)?;
    let starts_at = if request.mode == "seasonal" {
        app.config.cycle_starts_at(&request.cycle)
    } else {
        None
    };
    read(app.timeline_db, app.database_path, move |db| {
        let started = Instant::now();
        let tx = db.transaction()?;
        if storage::revisions(&tx, &request)? != expected {
            return Ok(Err(Failure {
                reason: "timeline_revision",
                message: "Timeline revision changed".into(),
            }));
        }
        let source = storage::read(&tx, &request)?;
        tx.commit()?;
        let Some(source) = source else {
            return Ok(Err(Failure {
                reason: "timeline_not_found",
                message: "Progression profile not found".into(),
            }));
        };
        // Next synchronizes this value to SQLite on read. Rust stays read-only.
        let Some(timeline) = full(&request, &source, starts_at) else {
            return Ok(Err(Failure {
                reason: "timeline_query",
                message: "Invalid timeline details".into(),
            }));
        };
        Ok(Ok(Computed {
            value: json!({"status":"ready","timeline":timeline}),
            queue_ms: started.duration_since(queued).as_millis() as u64,
            worker_ms: started.elapsed().as_millis() as u64,
        }))
    })
    .await?
}

fn valid(value: &Value, request: &TimelineRequest) -> bool {
    let timeline = &value["timeline"];
    let identity = &timeline["identity"];
    value["status"].as_str() == Some("ready")
        && identity["mode"].as_str() == Some(request.mode.as_str())
        && identity["cycleId"].as_str() == Some(request.cycle.as_str())
        && identity["aid"].as_u64() == Some(request.aid)
        && timeline["metrics"].is_object()
        && timeline["history"].is_object()
        && timeline["risk"].is_object()
        && timeline["longTerm"].is_object()
}

fn error(status: StatusCode, message: &str) -> Response {
    (
        status,
        [("cache-control", "no-store")],
        Json(json!({ "error": message })),
    )
        .into_response()
}

async fn response(mut loaded: Loaded, compact: bool, headers: &HeaderMap, app: &App) -> Response {
    let timeline = loaded
        .value
        .get_mut("timeline")
        .expect("validated timeline");
    let body = if compact {
        home(timeline)
    } else {
        timeline.take()
    };
    let bytes = Bytes::from(encoding::json_bytes(&body));
    let (bytes, compressed) = if bytes.len() >= encoding::MIN_BYTES
        && encoding::prefers_brotli(headers)
    {
        let reuse =
            loaded.cache == "hit" && !loaded.stale && bytes.len() <= encoding::MAX_REUSABLE_BYTES;
        let cached = reuse
            .then(|| app.brotli_cache.lock().unwrap().get(&bytes))
            .flatten();
        if let Some(output) = cached {
            (output, true)
        } else {
            let permit = app
                .brotli
                .clone()
                .acquire_owned()
                .await
                .expect("open Brotli queue");
            let input = bytes.clone();
            let output = tokio::task::spawn_blocking(move || {
                let _permit = permit;
                encoding::compress(&input)
            })
            .await;
            match output {
                Ok(Ok(output)) => {
                    let output = Bytes::from(output.into_boxed_slice());
                    if reuse {
                        app.brotli_cache
                            .lock()
                            .unwrap()
                            .insert(&bytes, output.clone());
                    }
                    (output, true)
                }
                _ => (bytes, false),
            }
        }
    } else {
        (bytes, false)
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
    if request.mode == "seasonal" && !app.config.ready(&request.cycle, crate::now_ms()) {
        return error(StatusCode::NOT_FOUND, "Seasonal progression unavailable");
    }
    let fallback =
        serde_json::to_string(&(CACHE_VERSION, &request.mode, &request.cycle, request.aid))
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
            CACHE_VERSION,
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
            .load_custom(
                key,
                fallback.clone(),
                crate::now_ms(),
                CACHE_TTL_MS,
                move |value, _| valid(value, &accepted),
                {
                    let app = app.clone();
                    let request = request.clone();
                    async move { compute(app, request, revisions).await }
                },
            )
            .await;
        match loaded {
            Ok(loaded) => return response(loaded, request.home, &headers, &app).await,
            Err(failure) => match failure.reason {
                "timeline_revision" => continue,
                "timeline_not_found" => {
                    return error(StatusCode::NOT_FOUND, "Progression profile not found");
                }
                "timeline_unavailable" => {
                    return error(StatusCode::SERVICE_UNAVAILABLE, "Progression unavailable");
                }
                _ => {
                    eprintln!("progression timeline query failed: {}", failure.message);
                    break;
                }
            },
        }
    }
    error(
        StatusCode::INTERNAL_SERVER_ERROR,
        "Failed to query progression timeline",
    )
}
