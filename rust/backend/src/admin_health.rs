#[path = "system_metrics.rs"]
mod system_metrics;
pub(crate) use system_metrics::report_system_metrics;

use crate::{
    admin_access::{self, AdminAuth},
    config, http,
};
use axum::{
    Router,
    extract::{RawQuery, State},
    http::{HeaderMap, StatusCode},
    response::Response,
    routing::{any, get},
};
use rusqlite::{Connection, OpenFlags, params};
use serde_json::{Value, json};
use std::{
    env,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use tokio::sync::Semaphore;

const FALLBACK_STAGE: &str = "CASE WHEN storage='unavailable' THEN 'storage'
 WHEN outcome='rate_limited' OR status=429 THEN 'rate_limit'
 WHEN source='upstream' THEN 'upstream'
 WHEN outcome='unavailable' THEN 'dependency'
 ELSE 'application' END";

struct Health {
    auth: AdminAuth,
    path: PathBuf,
    pending: Arc<Semaphore>,
}
fn read(path: &Path, domain: Option<String>, now: i64) -> rusqlite::Result<Value> {
    let db = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    db.busy_timeout(Duration::from_millis(100))?;
    let has_stage:bool=db.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('request_events') WHERE name='failure_stage')",[],|row|row.get(0)
    )?;
    let stage = if has_stage {
        format!("COALESCE(failure_stage,{FALLBACK_STAGE})")
    } else {
        FALLBACK_STAGE.into()
    };
    let extra = if domain.is_some() { " AND host=?3" } else { "" };
    let sql = format!(
        "SELECT COUNT(*),COALESCE(SUM(CASE WHEN status>=500 OR {stage}
      IN ('storage','application') THEN 1 ELSE 0 END),0),MIN(occurred_at),MAX(occurred_at)
      FROM request_events WHERE occurred_at>=?1 AND occurred_at<?2 AND operation!='risk_evaluation'
      AND (outcome IN ('error','unavailable','rate_limited') OR status>=500){extra}"
    );
    let from = now - 15 * 60_000;
    let map = |row: &rusqlite::Row<'_>| -> rusqlite::Result<Value> {
        let count = row.get::<_, i64>(0)?;
        let critical = row.get::<_, i64>(1)?;
        let status = if critical > 0 {
            "incident"
        } else if count > 0 {
            "degraded"
        } else {
            "healthy"
        };
        Ok(json!({"status":status,"activeIssueCount":count,
            "firstSeenAt":row.get::<_,Option<i64>>(2)?,"lastSeenAt":row.get::<_,Option<i64>>(3)?}))
    };
    if let Some(domain) = domain {
        db.query_row(&sql, params![from, now, domain], map)
    } else {
        db.query_row(&sql, params![from, now], map)
    }
}
fn unknown() -> Value {
    json!({"status":"degraded","activeIssueCount":0,"firstSeenAt":null,"lastSeenAt":null,"storageAvailable":false})
}
async fn route(
    State(state): State<Arc<Health>>,
    RawQuery(raw): RawQuery,
    headers: HeaderMap,
) -> Response {
    let now = crate::now_ms();
    if let Err(status) = state.auth.require(&headers, now) {
        return admin_access::respond(status, json!({"error":"admin_access_denied"}));
    }
    let Some(domain) = domain(raw.as_deref()) else {
        return admin_access::respond(StatusCode::BAD_REQUEST, json!({"error":"invalid_query"}));
    };
    let domain = (domain != "all").then(|| domain.to_owned());
    let Ok(permit) = state.pending.clone().try_acquire_owned() else {
        return admin_access::respond(StatusCode::OK, unknown());
    };
    let work = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        read(&state.path, domain, now).ok()
    });
    let outcome = tokio::time::timeout(Duration::from_secs(2), work)
        .await
        .ok()
        .and_then(Result::ok)
        .flatten()
        .unwrap_or_else(unknown);
    admin_access::respond(StatusCode::OK, outcome)
}
fn domain(raw: Option<&str>) -> Option<&'static str> {
    let raw = config::query(raw.unwrap_or_default());
    match raw.get("domain").map(String::as_str) {
        None | Some("" | "all") => Some("all"),
        Some("tarkovstats.online") => Some("tarkovstats.online"),
        Some("tarkovstats.ru") => Some("tarkovstats.ru"),
        _ => None,
    }
}

fn archive(path: &Path, domain: &str) -> rusqlite::Result<Option<Vec<Value>>> {
    let db = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    db.busy_timeout(Duration::from_millis(100))?;
    let present:bool=db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='analytics_monthly')",
        [],|row|row.get(0))?;
    if !present {
        return Ok(None);
    }
    let mut statement=db.prepare("SELECT month,min(first_ms) AS firstMs,max(last_ms) AS lastMs,
        coalesce(sum(events) FILTER(WHERE kind='page_views'),0) AS pageviews,
        coalesce(sum(events) FILTER(WHERE kind='request_events'),0) AS requests,
        sum(successes) AS successes,sum(server_errors) AS serverErrors,sum(rate_limited) AS rateLimited,
        sum(not_found) AS notFound,sum(cache_hits) AS cacheHits,
        round(1.0*sum(latency_sum_ms)/nullif(sum(events) FILTER(WHERE kind='request_events'),0),1) AS averageMs
        FROM main.analytics_monthly
        WHERE (kind='page_views' OR (kind='request_events' AND operation!='risk_evaluation'))
          AND (?1='all' OR host=?1)
        GROUP BY month ORDER BY month DESC")?;
    let results=statement.query_map([domain],|row|Ok(json!({
        "month":row.get::<_,String>("month")?,
        "firstMs":row.get::<_,Option<f64>>("firstMs")?,"lastMs":row.get::<_,Option<f64>>("lastMs")?,
        "pageviews":row.get::<_,f64>("pageviews")?,"requests":row.get::<_,f64>("requests")?,
        "successes":row.get::<_,Option<f64>>("successes")?,"serverErrors":row.get::<_,Option<f64>>("serverErrors")?,
        "rateLimited":row.get::<_,Option<f64>>("rateLimited")?,"notFound":row.get::<_,Option<f64>>("notFound")?,
        "cacheHits":row.get::<_,Option<f64>>("cacheHits")?,"averageMs":row.get::<_,Option<f64>>("averageMs")?,
    })))?.collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(Some(results))
}
async fn archive_route(
    State(state): State<Arc<Health>>,
    RawQuery(raw): RawQuery,
    headers: HeaderMap,
) -> Response {
    if let Err(status) = state.auth.require(&headers, crate::now_ms()) {
        return admin_access::respond(status, json!({"error":"admin_access_denied"}));
    }
    let Some(domain) = domain(raw.as_deref()) else {
        return admin_access::respond(StatusCode::BAD_REQUEST, json!({"error":"invalid_query"}));
    };
    let months = if let Ok(permit) = state.pending.clone().try_acquire_owned() {
        let work = tokio::task::spawn_blocking(move || {
            let _permit = permit;
            archive(&state.path, domain).ok().flatten()
        });
        tokio::time::timeout(Duration::from_secs(2), work)
            .await
            .ok()
            .and_then(Result::ok)
            .flatten()
    } else {
        None
    };
    admin_access::respond(StatusCode::OK, json!({"months":months}))
}

pub(crate) fn router() -> Router {
    let path = env::var_os("ADMIN_ANALYTICS_SQLITE_PATH")
        .filter(|p| !p.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/data/admin-analytics.db"));
    Router::new()
        .route(
            "/api/admin/archive",
            get(archive_route)
                .options(http::options)
                .fallback(http::method_not_allowed),
        )
        .route("/api/admin/archive/", any(http::trailing))
        .route(
            "/api/admin/health-signal",
            get(route)
                .options(http::options)
                .fallback(http::method_not_allowed),
        )
        .route("/api/admin/health-signal/", any(http::trailing))
        .with_state(Arc::new(Health {
            auth: AdminAuth::new(),
            path,
            pending: Arc::new(Semaphore::new(4)),
        }))
        .merge(system_metrics::router())
}
