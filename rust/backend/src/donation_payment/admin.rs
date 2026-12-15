use super::{
    edit::{self, Failure},
    normalize::{self, Invalid, MAX_BODY},
};
use crate::{
    admin_access::AdminAuth,
    http,
    showcase_admin::{allowed_origin, configured_origin, private},
};
use axum::{
    Router,
    body::to_bytes,
    extract::{Request, State},
    http::{HeaderValue, StatusCode},
    response::{IntoResponse, Response},
    routing::{any, post},
};
use http_body_util::LengthLimitError;
use serde_json::{Value, json};
use std::{error::Error, path::PathBuf, sync::Arc, time::Duration};
use tokio::sync::Semaphore;
use url::Origin;

struct Service {
    path: PathBuf,
    auth: AdminAuth,
    origin: Option<Origin>,
    pending: Arc<Semaphore>,
}
fn error(code: StatusCode, text: &str) -> Response {
    private(code, json!({"error":text}))
}
fn unavailable() -> Response {
    error(StatusCode::SERVICE_UNAVAILABLE, "Support content failed")
}
fn input_error(err: Invalid) -> Response {
    match err {
        Invalid::Data => error(StatusCode::BAD_REQUEST, "invalid_qr"),
        Invalid::TooLarge => error(StatusCode::PAYLOAD_TOO_LARGE, "qr_too_large"),
    }
}
enum ResultValue {
    Updated(Value),
    Invalid(String),
    BadImage(Invalid),
    Storage,
}
fn work(path: &std::path::Path, bytes: &[u8]) -> ResultValue {
    let Ok(body) =
        serde_json::from_slice::<Value>(bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes))
    else {
        return ResultValue::BadImage(Invalid::Data);
    };
    if !body.is_object() {
        return ResultValue::Invalid("Invalid support payment request".into());
    }
    let mut image = None;
    if matches!(
        body["action"].as_str(),
        Some("create_crypto" | "update_crypto")
    ) && let Some(value) = body.get("qr")
    {
        if body["action"] == "update_crypto"
            && (body["removeQr"] == true || body.get("removeQr").is_some_and(|v| !v.is_boolean()))
        {
            return ResultValue::Invalid("Invalid support payment request".into());
        }
        let Some(data) = value.as_str() else {
            return ResultValue::BadImage(Invalid::Data);
        };
        match normalize::from_base64(data) {
            Ok(normalized) => image = Some(normalized),
            Err(error) => return ResultValue::BadImage(error),
        }
    }
    match edit::apply(path, &body, image.as_ref()) {
        Ok(value) => ResultValue::Updated(value),
        Err(Failure::Invalid(message)) => ResultValue::Invalid(message),
        Err(Failure::Store) => ResultValue::Storage,
    }
}
async fn route(State(state): State<Arc<Service>>, request: Request) -> Response {
    let now = crate::now_ms();
    if let Err(status) = state.auth.require(request.headers(), now) {
        return error(
            status,
            if status == StatusCode::UNAUTHORIZED {
                "Unauthorized"
            } else {
                "Forbidden"
            },
        );
    }
    let is_json = request
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split(';').next())
        .is_some_and(|v| v.trim().eq_ignore_ascii_case("application/json"));
    if !is_json {
        return error(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "Content-Type must be application/json",
        );
    }
    if !allowed_origin(request.headers(), state.origin.as_ref()) {
        return error(StatusCode::FORBIDDEN, "Invalid origin");
    }
    if request
        .headers()
        .get("content-length")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.parse::<usize>().ok())
        .is_some_and(|n| n > MAX_BODY)
    {
        return input_error(Invalid::TooLarge);
    }
    let Ok(permit) = state.pending.clone().try_acquire_owned() else {
        return unavailable();
    };
    let bytes = match tokio::time::timeout(
        Duration::from_secs(8),
        to_bytes(request.into_body(), MAX_BODY),
    )
    .await
    {
        Ok(Ok(bytes)) => bytes,
        Ok(Err(err))
            if err
                .source()
                .is_some_and(|cause| cause.is::<LengthLimitError>()) =>
        {
            return input_error(Invalid::TooLarge);
        }
        _ => return input_error(Invalid::Data),
    };
    let result = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        work(&state.path, &bytes)
    })
    .await;
    match result {
        Ok(ResultValue::Updated(config)) => {
            private(StatusCode::OK, json!({"ok":true,"config":config}))
        }
        Ok(ResultValue::Invalid(message)) => error(StatusCode::BAD_REQUEST, &message),
        Ok(ResultValue::BadImage(error)) => input_error(error),
        _ => unavailable(),
    }
}
async fn options() -> Response {
    let mut response = StatusCode::NO_CONTENT.into_response();
    response
        .headers_mut()
        .insert("allow", HeaderValue::from_static("OPTIONS, POST"));
    response
}
pub(super) fn router() -> Router {
    let state = Arc::new(Service {
        path: crate::tracked_pve_http::configured_path(
            &["ADMIN_ANALYTICS_SQLITE_PATH"],
            "/data/admin-analytics.db",
        ),
        auth: AdminAuth::new(),
        origin: configured_origin(),
        pending: Arc::new(Semaphore::new(2)),
    });
    Router::new()
        .route(
            "/api/admin/support-payment",
            post(route)
                .options(options)
                .fallback(http::method_not_allowed),
        )
        .route("/api/admin/support-payment/", any(http::trailing))
        .with_state(state)
}
