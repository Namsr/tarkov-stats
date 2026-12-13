use crate::{
    admin_access::{AdminAuth, respond},
    http,
};
use axum::{
    Router,
    extract::{RawQuery, State},
    http::{HeaderMap, StatusCode},
    response::Response,
    routing::{any, get},
};
use serde_json::{Value, json};
use std::{env, path::PathBuf, sync::Arc, time::Duration};
use tokio::sync::Semaphore;

pub(crate) mod accounts;
mod accounts_http;
mod cloudflare;
pub(crate) mod health;
mod local;
mod summary;
const DAY: i64 = 86_400_000;

#[derive(Clone, Copy)]
struct Query {
    window: i64,
    domain: &'static str,
}
impl Query {
    fn read(raw: Option<&str>) -> Option<Self> {
        let params = url::form_urlencoded::parse(raw.unwrap_or("").as_bytes());
        let pick = |key: &str| {
            params
                .clone()
                .find(|(k, _)| k == key)
                .map(|(_, value)| value)
        };
        let window = match pick("period").as_deref() {
            Some("15m") => 15 * 60_000,
            Some("24h") => DAY,
            None | Some("" | "7d") => 7 * DAY,
            Some("30d") => 30 * DAY,
            Some("90d") => 90 * DAY,
            _ => return None,
        };
        let domain = match pick("domain").as_deref() {
            None | Some("" | "all") => "all",
            Some("tarkovstats.ru") => "tarkovstats.ru",
            Some("tarkovstats.online") => "tarkovstats.online",
            _ => return None,
        };
        Some(Self { window, domain })
    }
}
struct Traffic {
    auth: AdminAuth,
    cloud: cloudflare::Client,
    path: PathBuf,
    pending: Arc<Semaphore>,
}
async fn read(
    State(state): State<Arc<Traffic>>,
    RawQuery(raw): RawQuery,
    headers: HeaderMap,
) -> Response {
    let now = crate::now_ms();
    if let Err(status) = state.auth.require(&headers, now) {
        return respond(status, json!({"error":"admin_access_denied"}));
    }
    let Some(query) = Query::read(raw.as_deref()) else {
        return respond(StatusCode::BAD_REQUEST, json!({"error":"invalid_query"}));
    };
    let from = now - query.window;
    let Ok(permit) = state.pending.clone().try_acquire_owned() else {
        return respond(
            StatusCode::OK,
            with_local(cloudflare::empty(from, now, Some("upstream_error")), None),
        );
    };
    let permit = Arc::new(permit);
    let sqlite_permit = permit.clone();
    let path = state.path.clone();
    let sqlite = async {
        let task = tokio::task::spawn_blocking(move || {
            let _permit = sqlite_permit;
            local::read(&path, query, from, now)
        });
        tokio::time::timeout(Duration::from_secs(2), task)
            .await
            .ok()
            .and_then(Result::ok)
            .and_then(Result::ok)
    };
    let (traffic, aggregates) = tokio::join!(state.cloud.read(query, from, now), sqlite);
    drop(permit);
    respond(StatusCode::OK, with_local(traffic, aggregates))
}
fn with_local(mut cloud: Value, local: Option<local::Audience>) -> Value {
    let (engagement, auth, audience) = match local {
        Some(known) => (known.engagement, known.auth, known.audience),
        None => (Value::Null, Value::Null, Value::Null),
    };
    cloud["engagement"] = engagement;
    cloud["auth"] = auth;
    cloud["audience"] = audience;
    cloud
}

pub(crate) fn router() -> Router {
    let path = env::var_os("ADMIN_ANALYTICS_SQLITE_PATH")
        .filter(|p| !p.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/data/admin-analytics.db"));
    Router::new()
        .route(
            "/api/admin/traffic",
            get(read)
                .options(http::options)
                .fallback(http::method_not_allowed),
        )
        .route("/api/admin/traffic/", any(http::trailing))
        .route(
            "/api/admin/summary",
            get(summary::route)
                .options(http::options)
                .fallback(http::method_not_allowed),
        )
        .route("/api/admin/summary/", any(http::trailing))
        .route(
            "/api/admin/accounts",
            get(accounts_http::route)
                .options(http::options)
                .fallback(http::method_not_allowed),
        )
        .route("/api/admin/accounts/", any(http::trailing))
        .with_state(Arc::new(Traffic {
            auth: AdminAuth::new(),
            cloud: cloudflare::Client::new(),
            path,
            pending: Arc::new(Semaphore::new(4)),
        }))
}
