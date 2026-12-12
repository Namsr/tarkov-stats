//! Public support notices and goal only. Never read payment or admin state.
use crate::{config, http};
use axum::{
    Json, Router,
    extract::State,
    http::{HeaderMap, HeaderValue, header},
    response::{IntoResponse, Response},
    routing::{any, get},
};
use rusqlite::{Connection, OpenFlags, OptionalExtension, params};
use serde_json::{Value, json};
use std::{path::PathBuf, sync::Arc, time::Duration};
use tokio::sync::Semaphore;

struct Support {
    path: PathBuf,
    readers: Arc<Semaphore>,
}
pub fn router() -> Router {
    let path = std::env::var_os("ADMIN_ANALYTICS_SQLITE_PATH")
        .filter(|p| !p.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/data/admin-analytics.db"));
    Router::new()
        .route(
            "/api/support",
            get(read)
                .options(http::options)
                .fallback(http::method_not_allowed),
        )
        .route("/api/support/", any(http::trailing))
        .with_state(Arc::new(Support {
            path,
            readers: Arc::new(Semaphore::new(4)),
        }))
}
fn quality(token: &str) -> f64 {
    let token = config::trim(token);
    for (p, radix) in [("0x", 16), ("0b", 2), ("0o", 8)] {
        if let Some(value) = token.strip_prefix(p) {
            return u64::from_str_radix(value, radix).map_or(0.0, |q| q as f64);
        }
    }
    token.parse().unwrap_or(0.0)
}
fn language(headers: &HeaderMap) -> Option<&'static str> {
    let mut best = None;
    let mut present = false;
    for raw in headers.get_all(header::ACCEPT_LANGUAGE) {
        let Ok(value) = raw.to_str() else {
            continue;
        };
        if value.is_empty() {
            continue;
        }
        present = true;
        for entry in value.to_ascii_lowercase().split(',') {
            let mut tokens = entry.split(';');
            let tag = config::trim(tokens.next().unwrap_or_default());
            let lang = if tag == "en" || tag.starts_with("en-") {
                "en"
            } else if tag == "ru" || tag.starts_with("ru-") {
                "ru"
            } else {
                continue;
            };
            let q = tokens
                .find_map(|p| config::trim(p).strip_prefix("q="))
                .map(quality)
                .unwrap_or(1.0);
            if q.is_finite() && q > 0.0 && best.is_none_or(|(old, _)| q > old) {
                best = Some((q, lang));
            }
        }
    }
    present.then(|| best.map_or("ru", |(_, lang)| lang))
}
fn from_disk(path: &PathBuf, lang: Option<&str>) -> rusqlite::Result<Value> {
    let mut db = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    db.busy_timeout(Duration::from_millis(100))?;
    let snapshot = db.transaction()?;
    // Pre-language notices were migrated as "both" by the TS writer. Mirror
    // that view without creating tables or mutating a legacy database.
    let translated:bool=snapshot.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('support_notifications') WHERE name='language')",
        [],|r|r.get(0))?;
    let column = if translated { "language" } else { "'both'" };
    let sql = format!(
        "SELECT id,title,body,href,level,{column},created_at,updated_at
        FROM support_notifications WHERE is_active=1
        AND (?1 IS NULL OR {column}=?1 OR {column}='both') ORDER BY id LIMIT 20"
    );
    let mut statement = snapshot.prepare(&sql)?;
    let notifications=statement.query_map(params![lang],|r|{
        let level:String=r.get(4)?;
        let language:String=r.get(5)?;
        Ok(json!({"id":r.get::<_,i64>(0)?,"title":r.get::<_,String>(1)?,"body":r.get::<_,String>(2)?,
          "href":r.get::<_,Option<String>>(3)?,"level":if matches!(level.as_str(),"info"|"warn"|"danger"){&level}else{"info"},
          "language":if matches!(language.as_str(),"ru"|"en"|"both"){&language}else{"both"},
          "isActive":true,"createdAt":r.get::<_,i64>(6)?,"updatedAt":r.get::<_,i64>(7)?}))
    })?.collect::<rusqlite::Result<Vec<_>>>()?;
    let goal=snapshot.query_row(
        "SELECT id,collected_rub,goal_rub,usd_rate,updated_at FROM support_fundraising_goals
            WHERE is_active=1 ORDER BY id LIMIT 1",[],|r|Ok(json!({
        "id":r.get::<_,i64>(0)?,"collectedRub":r.get::<_,i64>(1)?,"goalRub":r.get::<_,i64>(2)?,
        "usdRate":r.get::<_,f64>(3)?,"isActive":true,"updatedAt":r.get::<_,i64>(4)?
      }))).optional()?;
    Ok(json!({"notifications":notifications,"goal":goal}))
}
async fn read(State(state): State<Arc<Support>>, headers: HeaderMap) -> Response {
    let mut body = None;
    if let Ok(Ok(permit)) = tokio::time::timeout(
        Duration::from_millis(150),
        state.readers.clone().acquire_owned(),
    )
    .await
    {
        let lang = language(&headers);
        body = tokio::task::spawn_blocking(move || {
            let _permit = permit;
            from_disk(&state.path, lang).ok()
        })
        .await
        .ok()
        .flatten();
    }
    let mut response =
        Json(body.unwrap_or_else(|| json!({"notifications":[],"goal":null}))).into_response();
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("public, max-age=30, s-maxage=60"),
    );
    response
        .headers_mut()
        .insert(header::VARY, HeaderValue::from_static("Accept-Language"));
    response
}
