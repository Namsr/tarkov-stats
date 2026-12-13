use super::{Window, read, runtime::Runtime, sources, summary};
use crate::{
    admin_access::{self, AdminAuth},
    http, now_ms,
};
use axum::{
    Router,
    extract::{RawQuery, State},
    http::{HeaderMap, StatusCode},
    response::Response,
    routing::{any, get},
};
use rusqlite::Error;
use serde_json::{Value, json};
use std::{
    collections::VecDeque,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::sync::Semaphore;

const DEADLINE: Duration = Duration::from_secs(90);
const RETAINED: usize = 3;
#[derive(Clone, Copy, PartialEq, Eq)]
enum Status {
    Running,
    Ready,
    Error,
}
impl Status {
    fn name(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Ready => "ready",
            Self::Error => "error",
        }
    }
    fn http(self) -> StatusCode {
        match self {
            Self::Running => StatusCode::ACCEPTED,
            Self::Ready => StatusCode::OK,
            Self::Error => StatusCode::SERVICE_UNAVAILABLE,
        }
    }
}
type Key = (i64, &'static str);
struct Entry {
    key: Key,
    started: i64,
    status: Status,
    report: Option<Arc<Value>>,
}
struct Jobs {
    admin: AdminAuth,
    path: PathBuf,
    table: Mutex<VecDeque<Entry>>,
    pending: Arc<Semaphore>,
    runtime: Arc<Runtime>,
}
fn report(path: &Path, w: Window, deadline: Instant) -> rusqlite::Result<Value> {
    let mut store = match summary::connect(path) {
        Ok(db) => Some(db),
        Err(Error::SqliteFailure(code, _)) if code.code == rusqlite::ErrorCode::CannotOpen => None,
        Err(error) => return Err(error),
    };
    if let Some(db) = store.as_mut() {
        db.progress_handler(8_000, Some(move || Instant::now() >= deadline))?;
    }
    let mut health = Value::Null;
    let mut freshness = Value::Null;
    let mut tx = None;
    if let Some(db) = store.as_mut() {
        let connection = db.transaction()?;
        let exists=connection.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='request_events' AND type='table')",
            [],|r|r.get::<_,bool>(0))?;
        if exists {
            let basic = summary::operations(&connection, w.query, w.from(), w.now)?;
            health = basic.health;
            freshness = basic.freshness;
            let detail = read(&connection, w)?;
            if let (Some(target), Value::Object(diagnostics)) = (health.as_object_mut(), detail) {
                target.extend(diagnostics);
            }
        }
        tx = Some(connection);
    }
    let auxiliary = sources::read(tx.as_deref(), w)?;
    if let Some(tx) = tx {
        tx.commit()?;
    }
    Ok(
        json!({"generatedAt":w.now,"period":summary::period(w.query),"domain":w.query.domain,
      "storageAvailable":!health.is_null(),"health":health,"freshness":freshness,
      "averagePublications":auxiliary["averagePublications"],
      "diagnostics":{"from":w.from(),"to":w.now,"browser":auxiliary["browser"],
        "system":auxiliary["system"],"collection":{
          "backend":"recorded_requests_excluding_read_only_risk_polls","browser":"supported_public_pages_dnt_respected",
          "runtime":"current_http_process_memory_last_120_samples","slowRequestLimit":30,
          "latencyPercentiles":"successful_requests","phaseDurations":"may_overlap_do_not_sum_percentiles",
          "browserValues":"milliseconds","clientReady":"navigation_to_react_effect_not_full_hydration",
          "browserApi":"resource_timing_includes_browser_cache_no_http_status","lcp":"initial_document_at_first_hidden",
          "browserRetentionDays":7,"browserDocumentSampleLimit":400,"browserMetricGroupLimit":150,
          "unmeasuredBrowserMetrics":["INP","CLS","full_hydration","client_render_after_api"]}}}),
    )
}
fn wire(status: Status, started: i64, value: Option<Arc<Value>>, runtime: &Runtime) -> Response {
    let mut result = value.map(|value| value.as_ref().clone());
    if let Some(report) = result.as_mut() {
        let from = report["diagnostics"]["from"].as_i64().unwrap_or(started);
        let to = report["diagnostics"]["to"].as_i64().unwrap_or(started);
        report["diagnostics"]["runtime"] = runtime.report(from, to);
    }
    admin_access::respond(
        status.http(),
        json!({"status":status.name(),"startedAt":started,"report":result}),
    )
}
async fn route(
    State(state): State<Arc<Jobs>>,
    RawQuery(raw): RawQuery,
    headers: HeaderMap,
) -> Response {
    let now = now_ms();
    if let Err(status) = state.admin.require(&headers, now) {
        return admin_access::respond(status, json!({"error":"admin_access_denied"}));
    }
    let text = raw.as_deref().unwrap_or("");
    let refresh = url::form_urlencoded::parse(text.as_bytes())
        .find(|(k, _)| k == "refresh")
        .map(|(_, v)| v.into_owned());
    let Some(query) = super::super::Query::read(raw.as_deref())
        .filter(|_| refresh.as_deref().is_none_or(|v| v == "1"))
    else {
        return admin_access::respond(StatusCode::BAD_REQUEST, json!({"error":"invalid_query"}));
    };
    let key = (query.window, query.domain);
    let mut rows = state
        .table
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let position = rows.iter().position(|row| row.key == key);
    if let Some(pos) = position {
        let row = &rows[pos];
        if row.status == Status::Running || refresh.is_none() {
            let (status, started, report) = (row.status, row.started, row.report.clone());
            drop(rows);
            return wire(status, started, report, &state.runtime);
        }
    }
    let old = position.and_then(|pos| rows[pos].report.clone());
    let Ok(permit) = state.pending.clone().try_acquire_owned() else {
        drop(rows);
        return wire(Status::Error, now, old, &state.runtime);
    };
    let entry = Entry {
        key,
        started: now,
        status: Status::Running,
        report: old.clone(),
    };
    if let Some(pos) = position {
        rows[pos] = entry;
    } else {
        if rows.len() == RETAINED {
            let Some(replace) = rows.iter().position(|row| row.status != Status::Running) else {
                drop(rows);
                return wire(Status::Error, now, None, &state.runtime);
            };
            rows.remove(replace);
        }
        rows.push_back(entry);
    }
    drop(rows);
    let worker = state.clone();
    tokio::spawn(async move {
        let path = worker.path.clone();
        let start = Instant::now();
        let result = tokio::task::spawn_blocking(move || {
            let _permit = permit;
            report(&path, Window { query, now }, start + DEADLINE)
        })
        .await
        .ok()
        .and_then(Result::ok);
        if let Some(row) = worker
            .table
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter_mut()
            .find(|row| row.key == key && row.started == now)
        {
            if let Some(tuple) = result {
                row.status = Status::Ready;
                row.report = Some(Arc::new(tuple));
            } else {
                row.status = Status::Error;
            }
        }
    });
    wire(Status::Running, now, old, &state.runtime)
}
pub(crate) fn router() -> Router {
    let path = crate::tracked_pve_http::configured_path(
        &["ADMIN_ANALYTICS_SQLITE_PATH"],
        "/data/admin-analytics.db",
    );
    Router::new()
        .route(
            "/api/admin/health-report",
            get(route)
                .options(http::options)
                .fallback(http::method_not_allowed),
        )
        .route("/api/admin/health-report/", any(http::trailing))
        .with_state(Arc::new(Jobs {
            admin: AdminAuth::new(),
            path,
            table: Mutex::new(VecDeque::new()),
            pending: Arc::new(Semaphore::new(2)),
            runtime: Runtime::start(),
        }))
}
