use crate::{
    admin_access::{self, AdminAuth},
    config, http,
};
use axum::{
    Router,
    body::to_bytes,
    extract::{RawQuery, Request, State},
    http::{HeaderValue, StatusCode},
    response::{IntoResponse, Response},
    routing::{any, get},
};
use ring::hmac;
use rusqlite::{
    Connection, OpenFlags, OptionalExtension, TransactionBehavior, params, params_from_iter,
    types::Value as Sql,
};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use std::{
    env,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use tokio::sync::Semaphore;

const SCHEMA: &str = include_str!("system_metrics.sql");
const DAY: i64 = 86_400_000;
const MINUTE: i64 = 60_000;
const INPUT: [&str; 23] = [
    "uptime_seconds",
    "load_1",
    "load_5",
    "load_15",
    "cpu_user",
    "cpu_nice",
    "cpu_system",
    "cpu_idle",
    "cpu_iowait",
    "cpu_irq",
    "cpu_softirq",
    "cpu_steal",
    "memory_total_bytes",
    "memory_available_bytes",
    "swap_total_bytes",
    "swap_free_bytes",
    "disk_total_bytes",
    "disk_used_bytes",
    "disk_available_bytes",
    "disk_read_sectors",
    "disk_write_sectors",
    "network_rx_bytes",
    "network_tx_bytes",
];
const DERIVED: [&str; 10] = [
    "cpu_percent",
    "memory_used_bytes",
    "memory_percent",
    "swap_used_bytes",
    "swap_percent",
    "disk_percent",
    "disk_read_bytes_per_second",
    "disk_write_bytes_per_second",
    "network_rx_bytes_per_second",
    "network_tx_bytes_per_second",
];
const FIELDS: [(&str, &str); 15] = [
    ("cpuPercent", "cpu_percent"),
    ("memoryUsedBytes", "memory_used_bytes"),
    ("memoryPercent", "memory_percent"),
    ("swapUsedBytes", "swap_used_bytes"),
    ("swapPercent", "swap_percent"),
    ("diskUsedBytes", "disk_used_bytes"),
    ("diskPercent", "disk_percent"),
    ("diskReadBytesPerSecond", "disk_read_bytes_per_second"),
    ("diskWriteBytesPerSecond", "disk_write_bytes_per_second"),
    ("networkRxBytesPerSecond", "network_rx_bytes_per_second"),
    ("networkTxBytesPerSecond", "network_tx_bytes_per_second"),
    ("load1", "load_1"),
    ("load5", "load_5"),
    ("load15", "load_15"),
    ("uptimeSeconds", "uptime_seconds"),
];
const EXTRA: [(&str, &str); 4] = [
    ("memoryTotalBytes", "memory_total_bytes"),
    ("swapTotalBytes", "swap_total_bytes"),
    ("diskTotalBytes", "disk_total_bytes"),
    ("diskAvailableBytes", "disk_available_bytes"),
];

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Sample {
    uptime_seconds: f64,
    load_1: f64,
    load_5: f64,
    load_15: f64,
    cpu_user: f64,
    cpu_nice: f64,
    cpu_system: f64,
    cpu_idle: f64,
    cpu_iowait: f64,
    cpu_irq: f64,
    cpu_softirq: f64,
    cpu_steal: f64,
    memory_total_bytes: f64,
    memory_available_bytes: f64,
    swap_total_bytes: f64,
    swap_free_bytes: f64,
    disk_total_bytes: f64,
    disk_used_bytes: f64,
    disk_available_bytes: f64,
    disk_read_sectors: f64,
    disk_write_sectors: f64,
    network_rx_bytes: f64,
    network_tx_bytes: f64,
}
impl Sample {
    fn raw(&self) -> [f64; 23] {
        [
            self.uptime_seconds,
            self.load_1,
            self.load_5,
            self.load_15,
            self.cpu_user,
            self.cpu_nice,
            self.cpu_system,
            self.cpu_idle,
            self.cpu_iowait,
            self.cpu_irq,
            self.cpu_softirq,
            self.cpu_steal,
            self.memory_total_bytes,
            self.memory_available_bytes,
            self.swap_total_bytes,
            self.swap_free_bytes,
            self.disk_total_bytes,
            self.disk_used_bytes,
            self.disk_available_bytes,
            self.disk_read_sectors,
            self.disk_write_sectors,
            self.network_rx_bytes,
            self.network_tx_bytes,
        ]
    }
    fn valid(&self) -> bool {
        let v = self.raw();
        v.into_iter()
            .all(|n| (0.0..=9_007_199_254_740_991.0).contains(&n))
            && self.memory_total_bytes > 0.0
            && self.memory_available_bytes <= self.memory_total_bytes
            && self.swap_free_bytes <= self.swap_total_bytes
            && self.disk_total_bytes > 0.0
            && self.disk_used_bytes <= self.disk_total_bytes
            && self.disk_available_bytes <= self.disk_total_bytes
            && cpu(&v).1 > 0.0
    }
}
fn cpu(v: &[f64; 23]) -> (f64, f64) {
    let busy = v[4] + v[5] + v[6] + v[9] + v[10] + v[11];
    (busy, busy + v[7] + v[8])
}
fn percent(used: f64, total: f64) -> f64 {
    (used / total * 100.0).clamp(0.0, 100.0)
}

fn derive(sample: &Sample, previous: Option<(i64, [f64; 23])>, now: i64) -> [Option<f64>; 10] {
    let current = sample.raw();
    let mut cpu_rate = None;
    let mut rates = [None; 4];
    if let Some((at, before)) = previous {
        let elapsed = now.saturating_sub(at);
        if (1..=15 * MINUTE).contains(&elapsed) && sample.uptime_seconds >= before[0] {
            let (busy, total) = cpu(&current);
            let (old_busy, old_total) = cpu(&before);
            if total > old_total && busy >= old_busy {
                cpu_rate = Some(percent(busy - old_busy, total - old_total));
            }
            for (slot, index) in rates.iter_mut().zip(19..23) {
                let delta = current[index] - before[index];
                let multiplier = if index <= 20 { 512.0 } else { 1.0 };
                *slot = (delta >= 0.0).then_some(delta * multiplier / (elapsed as f64 / 1000.0));
            }
        }
    }
    let mem = sample.memory_total_bytes - sample.memory_available_bytes;
    let swap = sample.swap_total_bytes - sample.swap_free_bytes;
    [
        cpu_rate,
        Some(mem),
        Some(percent(mem, sample.memory_total_bytes)),
        Some(swap),
        (sample.swap_total_bytes > 0.0).then(|| percent(swap, sample.swap_total_bytes)),
        Some(percent(sample.disk_used_bytes, sample.disk_total_bytes)),
        rates[0],
        rates[1],
        rates[2],
        rates[3],
    ]
}

fn record(path: &Path, sample: Sample) -> rusqlite::Result<()> {
    let mut db = Connection::open(path)?;
    db.busy_timeout(Duration::from_millis(150))?;
    let initialized:bool=db.query_row(
        "SELECT COUNT(*)=2 FROM sqlite_schema WHERE type='table' AND name IN ('system_metric_samples','system_metrics_meta')",
        [],|row|row.get(0))?;
    if !initialized {
        db.execute_batch(SCHEMA)?;
    }
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let now = crate::now_ms();
    let previous=tx.query_row("SELECT * FROM system_metric_samples WHERE occurred_at<?1 ORDER BY occurred_at DESC LIMIT 1",
        [now],|row| {
            let mut values=[0.0;23];
            for (value,name) in values.iter_mut().zip(INPUT) {*value=row.get(name)?;}
            Ok((row.get("occurred_at")?,values))
        }).optional()?;
    let fields = INPUT.into_iter().chain(DERIVED).collect::<Vec<_>>();
    let update = fields
        .iter()
        .map(|name| format!("{name}=excluded.{name}"))
        .collect::<Vec<_>>()
        .join(",");
    let placeholders = std::iter::repeat_n("?", fields.len() + 1)
        .collect::<Vec<_>>()
        .join(",");
    let insert = format!(
        "INSERT INTO system_metric_samples(occurred_at,{}) VALUES({placeholders})
        ON CONFLICT(occurred_at) DO UPDATE SET {update}",
        fields.join(",")
    );
    let values = std::iter::once(Sql::Integer(now))
        .chain(sample.raw().into_iter().map(Sql::Real))
        .chain(
            derive(&sample, previous, now)
                .into_iter()
                .map(|v| v.map_or(Sql::Null, Sql::Real)),
        );
    tx.execute(&insert, params_from_iter(values))?;
    let last: Option<String> = tx
        .query_row(
            "SELECT value FROM system_metrics_meta WHERE key='last_cleanup_at'",
            [],
            |row| row.get(0),
        )
        .optional()?;
    if now.saturating_sub(last.and_then(|v| v.parse::<i64>().ok()).unwrap_or(0)) >= 60 * MINUTE {
        tx.execute(
            "DELETE FROM system_metric_samples WHERE occurred_at<?1",
            [now - 90 * DAY],
        )?;
        tx.execute(
            "INSERT INTO system_metrics_meta(key,value) VALUES ('last_cleanup_at',?1)
             ON CONFLICT(key) DO UPDATE SET value=excluded.value",
            [now.to_string()],
        )?;
    }
    tx.commit()
}

fn point(row: &rusqlite::Row<'_>, latest: bool) -> rusqlite::Result<Value> {
    let mut out = Map::new();
    out.insert(
        "at".to_owned(),
        json!(row.get::<_, i64>(if latest { "occurred_at" } else { "at" })?),
    );
    for (field, sql) in FIELDS {
        out.insert(field.to_owned(), json!(row.get::<_, Option<f64>>(sql)?));
    }
    if latest {
        for (field, sql) in EXTRA {
            out.insert(field.to_owned(), json!(row.get::<_, Option<f64>>(sql)?));
        }
    }
    Ok(Value::Object(out))
}
fn range(
    path: &Path,
    now: i64,
    span: i64,
    bucket: i64,
    configured: bool,
) -> rusqlite::Result<Value> {
    let mut db = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    db.busy_timeout(Duration::from_millis(100))?;
    let tx = db.transaction()?;
    let from = now - span;
    let latest = tx
        .query_row(
            "SELECT * FROM system_metric_samples ORDER BY occurred_at DESC LIMIT 1",
            [],
            |row| point(row, true),
        )
        .optional()?;
    let count: i64 = tx.query_row(
        "SELECT COUNT(*) FROM system_metric_samples WHERE occurred_at>=?1 AND occurred_at<=?2",
        params![from, now],
        |row| row.get(0),
    )?;
    let means = FIELDS
        .iter()
        .map(|(_, column)| {
            let op = if *column == "uptime_seconds" {
                "MAX"
            } else {
                "AVG"
            };
            format!("{op}({column}) AS {column}")
        })
        .collect::<Vec<_>>()
        .join(",");
    let sql=format!("SELECT MAX(occurred_at) AS at,{means} FROM system_metric_samples
        WHERE occurred_at>=?1 AND occurred_at<=?2 GROUP BY CAST(occurred_at/?3 AS INTEGER) ORDER BY at");
    let points = tx
        .prepare(&sql)?
        .query_map(params![from, now, bucket], |row| point(row, false))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    tx.commit()?;
    Ok(
        json!({"available":true,"configured":configured,"latest":latest,"points":points,
        "sampleCount":count,"from":from,"to":now}),
    )
}

pub(crate) fn report_system_metrics(now: i64, span: i64, bucket: i64) -> Value {
    let path = crate::tracked_pve_http::configured_path(
        &["SYSTEM_METRICS_SQLITE_PATH"],
        "/data/system-metrics.db",
    );
    let configured = env::var("SYSTEM_METRICS_INGEST_TOKEN")
        .ok()
        .is_some_and(|token| config::trim(&token).encode_utf16().count() >= 32);
    let data = range(&path, now, span, bucket, configured)
        .ok()
        .map(|mut value| {
            if let Some(obj) = value.as_object_mut() {
                obj.remove("available");
                obj.remove("configured");
            }
            value
        });
    json!({"available":data.is_some(),"configured":configured,"scope":"host","data":data})
}

struct Metrics {
    path: PathBuf,
    admin: AdminAuth,
    key: hmac::Key,
    collector: Option<hmac::Tag>,
    jobs: Arc<Semaphore>,
}
fn error(status: StatusCode, text: &'static str) -> Response {
    admin_access::respond(status, json!({"error":text}))
}
fn no_data(configured: bool) -> Response {
    admin_access::respond(
        StatusCode::OK,
        json!({"available":false,"configured":configured,
        "reason":"storage_unavailable","latest":null,"points":[]}),
    )
}
async fn show(
    State(state): State<Arc<Metrics>>,
    RawQuery(raw): RawQuery,
    headers: axum::http::HeaderMap,
) -> Response {
    let now = crate::now_ms();
    if let Err(status) = state.admin.require(&headers, now) {
        return error(status, "admin_access_denied");
    }
    let query = config::query(raw.as_deref().unwrap_or_default());
    let (span, bucket) = match query.get("period").map(String::as_str) {
        Some("15m") => (15 * MINUTE, MINUTE),
        Some("24h") => (DAY, 5 * MINUTE),
        Some("30d") => (30 * DAY, 120 * MINUTE),
        Some("90d") => (90 * DAY, 360 * MINUTE),
        None | Some("" | "7d") => (7 * DAY, 30 * MINUTE),
        _ => return error(StatusCode::BAD_REQUEST, "invalid_query"),
    };
    let configured = state.collector.is_some();
    let Ok(permit) = state.jobs.clone().try_acquire_owned() else {
        return no_data(configured);
    };
    let read = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        range(&state.path, now, span, bucket, configured)
    });
    let outcome = tokio::time::timeout(Duration::from_secs(2), read)
        .await
        .ok()
        .and_then(Result::ok)
        .and_then(Result::ok);
    outcome.map_or_else(
        || no_data(configured),
        |data| admin_access::respond(StatusCode::OK, data),
    )
}
async fn ingest(State(state): State<Arc<Metrics>>, request: Request) -> Response {
    let Some(tag) = &state.collector else {
        return error(StatusCode::SERVICE_UNAVAILABLE, "collector_not_configured");
    };
    let bearer = request
        .headers()
        .get("authorization")
        .and_then(|value| value.to_str().ok())
        .and_then(|text| text.strip_prefix("Bearer "));
    if !bearer.is_some_and(|text| hmac::verify(&state.key, text.as_bytes(), tag.as_ref()).is_ok()) {
        return error(StatusCode::UNAUTHORIZED, "collector_access_denied");
    }
    let Some(bytes) =
        tokio::time::timeout(Duration::from_secs(2), to_bytes(request.into_body(), 8192))
            .await
            .ok()
            .and_then(Result::ok)
    else {
        return error(StatusCode::BAD_REQUEST, "invalid_json");
    };
    let Ok(value) =
        serde_json::from_slice::<Value>(bytes.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(&bytes))
    else {
        return error(StatusCode::BAD_REQUEST, "invalid_json");
    };
    let Ok(sample) = serde_json::from_value::<Sample>(value) else {
        return error(StatusCode::BAD_REQUEST, "invalid_sample");
    };
    if !sample.valid() {
        return error(StatusCode::BAD_REQUEST, "invalid_sample");
    }
    let Ok(permit) = state.jobs.clone().try_acquire_owned() else {
        return error(StatusCode::SERVICE_UNAVAILABLE, "storage_unavailable");
    };
    let write = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        // Set the sample timestamp at the start of the actual write so an
        // earlier waiting request cannot invert counter history.
        record(&state.path, sample)
    });
    if !matches!(write.await, Ok(Ok(()))) {
        return error(StatusCode::SERVICE_UNAVAILABLE, "storage_unavailable");
    }
    let mut res = StatusCode::NO_CONTENT.into_response();
    res.headers_mut()
        .insert("cache-control", HeaderValue::from_static("no-store"));
    res.headers_mut()
        .insert("x-robots-tag", HeaderValue::from_static("noindex"));
    res
}
async fn options() -> Response {
    let mut res = StatusCode::NO_CONTENT.into_response();
    res.headers_mut().insert(
        "allow",
        HeaderValue::from_static("GET, HEAD, OPTIONS, POST"),
    );
    res
}
pub(crate) fn router() -> Router {
    let key = hmac::Key::new(hmac::HMAC_SHA256, b"tarkovstats.system-metrics.bearer.v1");
    let collector = env::var("SYSTEM_METRICS_INGEST_TOKEN")
        .ok()
        .map(|value| config::trim(&value).to_owned())
        .filter(|token| token.encode_utf16().count() >= 32)
        .map(|token| hmac::sign(&key, token.as_bytes()));
    let path = env::var_os("SYSTEM_METRICS_SQLITE_PATH")
        .filter(|p| !p.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/data/system-metrics.db"));
    let state = Arc::new(Metrics {
        path,
        admin: AdminAuth::new(),
        key,
        collector,
        jobs: Arc::new(Semaphore::new(4)),
    });
    Router::new()
        .route(
            "/api/admin/system-metrics",
            get(show)
                .post(ingest)
                .options(options)
                .fallback(http::method_not_allowed),
        )
        .route("/api/admin/system-metrics/", any(http::trailing))
        .with_state(state)
}
