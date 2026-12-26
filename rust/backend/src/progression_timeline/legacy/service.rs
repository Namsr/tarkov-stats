use super::{Kind, series};
use crate::{
    cache::Cache,
    compute::{Computed, Failure},
    config::Config,
    http, now_ms,
    progression_timeline::{TimelineRequest, details, history, static_risk, storage},
};
use axum::{
    Json, Router,
    extract::{RawQuery, State},
    http::{HeaderValue, StatusCode},
    response::{IntoResponse, Response},
    routing::{any, get},
};
use rusqlite::{Connection, OpenFlags};
use serde_json::{Value, json};
use std::{
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::sync::Semaphore;

const TTL: f64 = 18_000_000.0;
const VERSION: &str = "seasonal-legacy-series-rust-v2";
const DEADLINE: Duration = Duration::from_secs(8);
const PATH: &str = "/api/seasonal/progression";
#[derive(Clone)]
struct App {
    config: Config,
    cache: Cache,
    path: Arc<PathBuf>,
    pending: Arc<Semaphore>,
    assembly: Arc<Semaphore>,
}
#[derive(Clone)]
struct Request {
    key: TimelineRequest,
    kind: Kind,
}
fn parse(raw: &str) -> Option<Request> {
    if raw.len() > 1024 {
        return None;
    }
    let (mut cycle, mut aid, mut kind) = (None, None, None);
    for (field, val) in url::form_urlencoded::parse(raw.as_bytes()) {
        match field.as_ref() {
            "cycle" if cycle.is_none() => {
                cycle = crate::config::cycle(&val).filter(|s| s != "persistent")
            }
            "aid" if aid.is_none() => {
                if val.is_empty()
                    || val.starts_with('0')
                    || !val.bytes().all(|c| c.is_ascii_digit())
                {
                    return None;
                }
                aid = val
                    .parse::<u64>()
                    .ok()
                    .filter(|n| (1..=9_007_199_254_740_991).contains(n));
                aid?;
            }
            "kind" if kind.is_none() => {
                kind = Kind::parse(&val);
                kind?;
            }
            _ => return None,
        }
        if field == "cycle" && cycle.is_none() {
            return None;
        }
    }
    Some(Request {
        key: TimelineRequest {
            mode: "seasonal".into(),
            cycle: cycle?,
            aid: aid?,
            home: false,
        },
        kind: kind?,
    })
}
impl App {
    fn connect(&self) -> rusqlite::Result<Connection> {
        let db = Connection::open_with_flags(
            self.path.as_ref(),
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        db.busy_timeout(Duration::from_millis(250))?;
        Ok(db)
    }
}
fn db_status(error: rusqlite::Error) -> Failure {
    let code = error.sqlite_error_code();
    let message = error.to_string();
    let unavailable = matches!(
        code,
        Some(
            rusqlite::ErrorCode::CannotOpen
                | rusqlite::ErrorCode::DatabaseBusy
                | rusqlite::ErrorCode::DatabaseLocked
                | rusqlite::ErrorCode::OperationInterrupted
        )
    ) || message.contains("no such table")
        || message.contains("no such column");
    Failure {
        reason: if unavailable {
            "legacy_unavailable"
        } else {
            "legacy_query"
        },
        message: "legacy progression store unreadable".into(),
    }
}
fn failed(reason: &'static str) -> Failure {
    Failure {
        reason,
        message: reason.into(),
    }
}
async fn revisions(app: App, key: TimelineRequest) -> Result<storage::Revisions, Failure> {
    let permit = app
        .pending
        .clone()
        .try_acquire_owned()
        .map_err(|_| failed("legacy_unavailable"))?;
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        let db = app.connect().map_err(db_status)?;
        storage::revisions(&db, &key).map_err(db_status)
    })
    .await
    .map_err(|_| failed("legacy_unavailable"))?
}
async fn build(app: App, request: Request, rev: storage::Revisions) -> Result<Computed, Failure> {
    let waiting = Instant::now();
    let permit = app
        .assembly
        .clone()
        .try_acquire_owned()
        .map_err(|_| failed("legacy_unavailable"))?;
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        let started = Instant::now();
        let deadline = started + DEADLINE;
        let mut db = app.connect().map_err(db_status)?;
        db.progress_handler(8_000, Some(move || Instant::now() >= deadline))
            .map_err(db_status)?;
        let tx = db.transaction().map_err(db_status)?;
        let check = storage::revisions(&tx, &request.key).map_err(db_status)?;
        if check != rev {
            return Err(failed("legacy_revision"));
        }
        let key = &request.key;
        let Some(parts) = storage::legacy_parts(&tx, key).map_err(db_status)? else {
            return Err(failed("legacy_not_found"));
        };
        let mut value = series(&tx, &key.cycle, key.aid as i64, request.kind).map_err(db_status)?;
        let (static_score, static_reasons) = static_risk::score(&parts.profile, None);
        let (risk, long_term) =
            details::details(&parts.intervals, None, static_score, static_reasons)
                .ok_or_else(|| failed("legacy_query"))?;
        value["history"] = history(&parts.history, &parts.counts);
        value["risk"] = risk;
        value["longTerm"] = long_term;
        tx.commit().map_err(db_status)?;
        Ok(Computed {
            value,
            queue_ms: waiting
                .elapsed()
                .saturating_sub(started.elapsed())
                .as_millis() as u64,
            worker_ms: started.elapsed().as_millis() as u64,
        })
    })
    .await
    .map_err(|_| failed("legacy_unavailable"))?
}
fn error(status: StatusCode, text: &str) -> Response {
    (
        status,
        [("cache-control", "no-store")],
        Json(json!({"error":text})),
    )
        .into_response()
}
fn failure_response(reason: &str) -> Option<Response> {
    match reason {
        "legacy_not_found" => Some(error(StatusCode::NOT_FOUND, "Season cycle not found")),
        "legacy_unavailable" | "unavailable" | "compute_timeout" | "response_timeout" => Some(
            error(StatusCode::SERVICE_UNAVAILABLE, "Progression unavailable"),
        ),
        _ => None,
    }
}
fn valid(body: &Value, request: &Request) -> bool {
    body["identity"]["aid"].as_u64() == Some(request.key.aid)
        && body["identity"]["cycleId"].as_str() == Some(request.key.cycle.as_str())
        && body["identity"]["mode"] == "seasonal"
        && body["kind"] == request.kind.name()
        && body["player"].is_array()
        && body["nearby"].is_array()
        && body["overall"].is_array()
        && body["history"].is_object()
        && body["risk"].is_object()
        && body["longTerm"].is_object()
}
async fn serve(State(app): State<App>, RawQuery(raw): RawQuery) -> Response {
    let now = now_ms();
    if app
        .config
        .cycle
        .as_deref()
        .is_none_or(|cycle| !app.config.readable(cycle, now))
    {
        return error(StatusCode::NOT_FOUND, "Seasonal progression unavailable");
    }
    let Some(request) = raw.as_deref().and_then(parse) else {
        return error(StatusCode::BAD_REQUEST, "Invalid progression request");
    };
    if !app.config.readable(&request.key.cycle, now) {
        return error(StatusCode::NOT_FOUND, "Seasonal progression unavailable");
    }
    let fallback = json!([
        VERSION,
        request.key.cycle,
        request.key.aid,
        request.kind.name()
    ])
    .to_string();
    for _ in 0..2 {
        let revision = revisions(app.clone(), request.key.clone()).await;
        let key = match revision {
            Ok(rev) => json!([
                VERSION,
                request.key.cycle,
                request.key.aid,
                request.kind.name(),
                rev.personal,
                rev.population
            ])
            .to_string(),
            Err(_) => json!([
                VERSION,
                request.key.cycle,
                request.key.aid,
                request.kind.name(),
                "unavailable"
            ])
            .to_string(),
        };
        let accepted = request.clone();
        let compute_app = app.clone();
        let compute_request = request.clone();
        let loaded = app
            .cache
            .load_custom(
                key,
                fallback.clone(),
                now,
                TTL,
                move |value, _| valid(value, &accepted),
                async move { build(compute_app, compute_request, revision?).await },
            )
            .await;
        match loaded {
            Ok(loaded) => {
                let body = crate::progression_timeline::encoding::json_bytes(&loaded.value);
                let mut reply = Response::new(axum::body::Body::from(body));
                reply
                    .headers_mut()
                    .insert("content-type", HeaderValue::from_static("application/json"));
                let headers = reply.headers_mut();
                headers.insert("cache-control", HeaderValue::from_static("no-store"));
                headers.insert(
                    "x-statistics-stale",
                    HeaderValue::from_static(if loaded.stale { "1" } else { "0" }),
                );
                headers.insert(
                    "x-statistics-generated-at",
                    HeaderValue::from_str(&loaded.generated_at.to_string())
                        .expect("valid timestamp"),
                );
                if loaded.stale {
                    headers.insert("retry-after", HeaderValue::from_static("5"));
                }
                return reply;
            }
            Err(failure) if failure.reason == "legacy_revision" => continue,
            Err(failure) => {
                if let Some(reply) = failure_response(failure.reason) {
                    return reply;
                }
                break;
            }
        }
    }
    error(
        StatusCode::INTERNAL_SERVER_ERROR,
        "Failed to query progression",
    )
}
pub(crate) fn router(config: Config, cache: Cache) -> Router {
    let path = crate::tracked_pve_http::configured_path(
        &["PROGRESSION_SQLITE_PATH", "PROGRESSION_DB_PATH"],
        "/data/progression.db",
    );
    Router::new()
        .route(
            PATH,
            get(serve)
                .options(http::options)
                .fallback(http::method_not_allowed),
        )
        .route("/api/seasonal/progression/", any(http::trailing))
        .with_state(App {
            config,
            cache,
            path: path.into(),
            pending: Arc::new(Semaphore::new(8)),
            assembly: Arc::new(Semaphore::new(1)),
        })
}

#[cfg(test)]
mod failure_tests {
    use super::*;
    #[test]
    fn cold_response_timeout_is_service_unavailable() {
        for reason in [
            "response_timeout",
            "compute_timeout",
            "legacy_unavailable",
            "unavailable",
        ] {
            let response = failure_response(reason).unwrap();
            assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
            assert_eq!(response.headers()["cache-control"], "no-store");
        }
        assert_eq!(
            failure_response("legacy_not_found").unwrap().status(),
            StatusCode::NOT_FOUND
        );
        assert!(failure_response("legacy_revision").is_none());
        assert!(failure_response("unexpected").is_none());
    }
}
