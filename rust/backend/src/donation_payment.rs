//! Public support configuration and QR bytes plus a separately gated admin editor.
mod admin;
pub(crate) mod edit;
mod normalize;
#[cfg(debug_assertions)]
pub(crate) mod normalize_fixture;
use crate::{arena, config, http};
use axum::{
    Json, Router,
    extract::{RawQuery, State},
    http::{HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{any, get},
};
use rusqlite::{Connection, OpenFlags, OptionalExtension, params};
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use tokio::sync::Semaphore;

const DEFAULT: &str = include_str!("../../shared/support-payment-defaults.json");
const PAY_CACHE: &str = "public, max-age=15, s-maxage=30";
const QR_CACHE: &str = "public, max-age=31536000, immutable";
// These historical URLs are not revision-addressed. Only bundled, named files are served.
const DEFAULT_QR: [(&str, &[u8]); 4] = [
    (
        "/support/qr/btc-bitcoin.png",
        include_bytes!("../../../public/support/qr/btc-bitcoin.png"),
    ),
    (
        "/support/qr/eth-ethereum-erc20.png",
        include_bytes!("../../../public/support/qr/eth-ethereum-erc20.png"),
    ),
    (
        "/support/qr/usdt-ethereum-erc20.png",
        include_bytes!("../../../public/support/qr/usdt-ethereum-erc20.png"),
    ),
    (
        "/support/qr/usdt-ton.png",
        include_bytes!("../../../public/support/qr/usdt-ton.png"),
    ),
];

struct Service {
    path: PathBuf,
    permits: Arc<Semaphore>,
    defaults: Value,
}
pub fn router() -> Router {
    let path = std::env::var_os("ADMIN_ANALYTICS_SQLITE_PATH")
        .filter(|p| !p.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/data/admin-analytics.db"));
    let state = Arc::new(Service {
        path,
        permits: Arc::new(Semaphore::new(4)),
        defaults: serde_json::from_str(DEFAULT).expect("bundled payment JSON"),
    });
    let router = Router::new()
        .route(
            "/api/support/payment",
            get(payment)
                .options(http::options)
                .fallback(http::method_not_allowed),
        )
        .route(
            "/api/support/qr",
            get(qr)
                .options(http::options)
                .fallback(http::method_not_allowed),
        )
        .route("/api/support/payment/", any(http::trailing))
        .route("/api/support/qr/", any(http::trailing))
        .with_state(state)
        .merge(admin::router());
    DEFAULT_QR.into_iter().fold(router, |app, (path, png)| {
        app.route(
            path,
            get(move || async move {
                (
                    [
                        (header::CONTENT_TYPE, "image/png"),
                        (header::CACHE_CONTROL, "public, max-age=300"),
                    ],
                    png,
                )
            }),
        )
    })
}

fn open(path: &Path) -> rusqlite::Result<Connection> {
    let db = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    db.busy_timeout(Duration::from_millis(100))?;
    Ok(db)
}
fn config_at(path: &Path, defaults: &Value) -> rusqlite::Result<Option<Value>> {
    let mut db = open(path)?;
    let snapshot = db.transaction()?;
    let config = config_from(&snapshot, defaults, true)?;
    if config.is_none() {
        validate_unseeded_schema(&snapshot)?;
    }
    Ok(config)
}

fn validate_unseeded_schema(snapshot: &Connection) -> rusqlite::Result<()> {
    let tables: u32 = snapshot.query_row(
        "SELECT COUNT(*) FROM sqlite_schema WHERE type = 'table' AND name IN
         ('support_settings','support_donation_links','support_bank_card','support_crypto_methods')",
        [],
        |row| row.get(0),
    )?;
    if tables != 4 {
        return Err(rusqlite::Error::InvalidQuery);
    }
    // A settings marker lookup alone does not prove the payment store exists.
    // Resolve the public columns without executing a query over payment rows.
    drop(snapshot.prepare(
        "SELECT s.key,s.value,d.id,d.name,d.href,d.sort_order,b.id,b.number,b.details,
                c.id,c.asset,c.network,c.address,c.qr_data,c.qr_revision,c.qr_src,c.sort_order
         FROM support_settings s, support_donation_links d, support_bank_card b, support_crypto_methods c
         LIMIT 0",
    )?);
    Ok(())
}
fn config_from(
    snapshot: &Connection,
    defaults: &Value,
    public: bool,
) -> rusqlite::Result<Option<Value>> {
    if !snapshot.query_row(
        "SELECT EXISTS(SELECT 1 FROM support_settings WHERE key='payment_seeded')",
        [],
        |r| r.get::<_, bool>(0),
    )? {
        // A virgin database can display defaults without seeding or journaling.
        return Ok(None);
    }
    let mut s = snapshot.prepare(if public {
        "SELECT id,name,href FROM support_donation_links ORDER BY sort_order,id LIMIT 12"
    } else {
        "SELECT id,name,href FROM support_donation_links ORDER BY sort_order,id"
    })?;
    let donations=s.query_map([],|r|Ok(json!({"id":r.get::<_,i64>(0)?,"name":r.get::<_,String>(1)?,"href":r.get::<_,String>(2)?})))?.collect::<rusqlite::Result<Vec<_>>>()?;
    let bank = snapshot
        .query_row(
            "SELECT number, details FROM support_bank_card WHERE id=1",
            [],
            |r| Ok(json!({"number":r.get::<_,String>(0)?,"details":r.get::<_,String>(1)?})),
        )
        .optional()?
        .unwrap_or_else(|| defaults["bank"].clone());
    let mut s = snapshot.prepare(if public {
        "SELECT id,asset,network,address,qr_data IS NOT NULL,qr_revision,qr_src FROM support_crypto_methods ORDER BY sort_order,id LIMIT 16"
    } else {"SELECT id,asset,network,address,qr_data IS NOT NULL,qr_revision,qr_src FROM support_crypto_methods ORDER BY sort_order,id"})?;
    let crypto=s.query_map([],|r|{
       let id=r.get::<_,i64>(0)?;
       let version=r.get::<_,Option<String>>(5)?;
       let qr_src=match version.filter(|s|!s.is_empty()){
          Some(version) if r.get::<_,bool>(4)?=>Some(format!("/api/support/qr?id={id}&v={version}")),
          _=>r.get::<_,Option<String>>(6)?.filter(|s|!s.is_empty()),
       };
       Ok(json!({"id":id,"asset":r.get::<_,String>(1)?,"network":r.get::<_,String>(2)?,"address":r.get::<_,String>(3)?,"qrSrc":qr_src}))
    })?.collect::<rusqlite::Result<Vec<_>>>()?;
    let raw = snapshot
        .query_row(
            "SELECT value FROM support_settings WHERE key='payment_sections'",
            [],
            |r| r.get::<_, String>(0),
        )
        .optional()?
        .and_then(|s| serde_json::from_str::<Value>(&s).ok())
        .unwrap_or_default();
    let sections = json!({"donations":raw["donations"].as_bool().unwrap_or(true),"bank":raw["bank"].as_bool().unwrap_or(true),"crypto":raw["crypto"].as_bool().unwrap_or(true)});
    Ok(Some(
        json!({"donations":donations,"bank":bank,"crypto":crypto,"sections":sections}),
    ))
}

async fn permit(state: &Service) -> Option<tokio::sync::OwnedSemaphorePermit> {
    tokio::time::timeout(
        Duration::from_millis(150),
        state.permits.clone().acquire_owned(),
    )
    .await
    .ok()?
    .ok()
}
fn payment_unavailable() -> Response {
    (
        StatusCode::SERVICE_UNAVAILABLE,
        [(header::CACHE_CONTROL, "no-store")],
        Json(json!({"error":"Support payment information is unavailable"})),
    )
        .into_response()
}

async fn payment(State(state): State<Arc<Service>>) -> Response {
    let Some(permit) = permit(&state).await else {
        return payment_unavailable();
    };
    let source = state.clone();
    let Ok(Ok(config)) = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        config_at(&source.path, &source.defaults)
    })
    .await
    else {
        return payment_unavailable();
    };
    // Only a successful read of an unseeded store may use the shipped defaults.
    let mut response = Json(config.unwrap_or_else(|| state.defaults.clone())).into_response();
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static(PAY_CACHE));
    response
}

fn read_qr(path: &Path, id: i64, revision: &str) -> rusqlite::Result<Option<(String, Vec<u8>)>> {
    let Ok(db) = open(path) else {
        return Ok(None);
    };
    if !db.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='support_crypto_methods' AND type='table')",[],|r|r.get::<_,bool>(0))?{
       return Ok(None);
    }
    db.query_row("SELECT qr_mime,qr_data FROM support_crypto_methods WHERE id=?1 AND qr_revision=?2
       AND qr_mime IN ('image/webp','image/png','image/jpeg') AND length(qr_data) BETWEEN 1 AND 4194304",params![id,revision],
       |r|Ok((r.get(0)?,r.get(1)?))).optional()
}
async fn qr(State(state): State<Arc<Service>>, RawQuery(query): RawQuery) -> Response {
    let answer = |mut response: Response| {
        response.headers_mut().insert(
            header::CONTENT_DISPOSITION,
            HeaderValue::from_static("inline"),
        );
        response
    };
    let params = config::query(query.as_deref().unwrap_or(""));
    let id = params.get("id").and_then(|s| arena::number(s)).filter(|n| {
        n.is_finite() && n.fract() == 0.0 && (1.0..=9_007_199_254_740_991.0).contains(n)
    });
    let revision = params.get("v").filter(|s| {
        s.len() == 64
            && s.bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    });
    let (Some(id), Some(revision)) = (id, revision) else {
        return answer(
            (StatusCode::BAD_REQUEST, Json(json!({"error":"invalid_qr"}))).into_response(),
        );
    };
    let Some(permit) = permit(&state).await else {
        return answer(StatusCode::SERVICE_UNAVAILABLE.into_response());
    };
    let revision = revision.clone();
    match tokio::task::spawn_blocking(move || {
        let _permit = permit;
        read_qr(&state.path, id as i64, &revision)
    })
    .await
    {
        Ok(Ok(Some((mime, bytes)))) => {
            let length = HeaderValue::from(bytes.len() as u64);
            let mut response = bytes.into_response();
            response
                .headers_mut()
                .insert(header::CONTENT_LENGTH, length);
            response.headers_mut().insert(
                header::CONTENT_TYPE,
                HeaderValue::from_str(&mime).expect("allowlisted image MIME"),
            );
            response
                .headers_mut()
                .insert(header::CACHE_CONTROL, HeaderValue::from_static(QR_CACHE));
            answer(response)
        }
        Ok(Ok(None)) => answer(StatusCode::NOT_FOUND.into_response()),
        _ => answer(StatusCode::SERVICE_UNAVAILABLE.into_response()),
    }
}
