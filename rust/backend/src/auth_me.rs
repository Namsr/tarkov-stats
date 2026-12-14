use crate::{
    auth_callback::{Telemetry, User, cookie, signing_key},
    http,
};
use axum::{
    Json, Router,
    extract::State,
    http::{HeaderMap, HeaderValue},
    response::{IntoResponse, Response},
    routing::{any, get},
};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use ring::hmac;
use serde_json::{Value, json};
use std::{sync::Arc, time::Duration};
use tokio::sync::Semaphore;

struct SessionReader {
    signing: Option<hmac::Key>,
    telemetry: Arc<Telemetry>,
    pending: Arc<Semaphore>,
}

pub(crate) fn signed_claims(key: &hmac::Key, token: &str, now: i64) -> Option<Value> {
    if token.len() > 4096 {
        return None;
    }
    let mut parts = token.split('.');
    let header = parts.next()?;
    let payload = parts.next()?;
    let signature = parts.next()?;
    if parts.next().is_some() || header.len() > 512 {
        return None;
    }
    let options: Value = serde_json::from_slice(&URL_SAFE_NO_PAD.decode(header).ok()?).ok()?;
    if options["alg"] != "HS256"
        || options.get("crit").is_some()
        || options
            .get("b64")
            .is_some_and(|value| value != &Value::Bool(true))
    {
        return None;
    }
    let signature = URL_SAFE_NO_PAD.decode(signature).ok()?;
    let signed = &token.as_bytes()[..header.len() + 1 + payload.len()];
    hmac::verify(key, signed, &signature).ok()?;
    let claims: Value = serde_json::from_slice(&URL_SAFE_NO_PAD.decode(payload).ok()?).ok()?;
    if claims["exp"].as_i64()? <= now
        || claims
            .get("nbf")
            .is_some_and(|value| value.as_i64().is_none_or(|date| date > now))
        || claims
            .get("iat")
            .is_some_and(|value| value.as_i64().is_none())
    {
        return None;
    }
    Some(claims)
}

pub(crate) fn verify(key: &hmac::Key, token: &str, now: i64) -> Option<User> {
    let claims = signed_claims(key, token, now)?;
    // A purpose-bound cookie must never create a signed-in user, even if an
    // installation inadvertently configures identical signing secrets.
    if claims.get("scope").is_some() {
        return None;
    }
    let sub = claims["sub"]
        .as_str()
        .filter(|sub| crate::auth_callback::valid_subject(sub))?;
    let field = |key: &str| claims[key].as_str().unwrap_or_default().to_owned();
    Some(User {
        sub: sub.into(),
        email: field("email"),
        name: field("name"),
        picture: field("picture"),
    })
}

pub(crate) fn session_subject(key: &hmac::Key, headers: &HeaderMap, now: i64) -> Option<String> {
    let token = cookie(headers, "session")?;
    verify(key, &token, now / 1000).map(|user| user.sub)
}

async fn me(State(state): State<Arc<SessionReader>>, headers: HeaderMap) -> Response {
    let now = crate::now_ms();
    let user = state.signing.as_ref().and_then(|key| {
        let session = cookie(&headers, "session")?;
        verify(key, &session, now / 1000)
    });
    let admin = user
        .as_ref()
        .is_some_and(|user| state.telemetry.is_admin(&user.sub));
    let role = if let Some(user) = user.clone()
        && let Ok(permit) = state.pending.clone().try_acquire_owned()
    {
        let telemetry = state.telemetry.clone();
        let db = tokio::task::spawn_blocking(move || {
            let _permit = permit;
            let role = if admin {
                Some("moderator")
            } else {
                telemetry.axis_role(&user.sub)
            };
            let _ = telemetry.record(&user, false, now);
            role
        });
        tokio::time::timeout(Duration::from_millis(200), db)
            .await
            .ok()
            .and_then(|reply| reply.ok())
            .flatten()
    } else {
        None
    };
    let mut response = Json(json!({
        "user":user, "isAdmin":admin, "canEditAxisKda":admin || role == Some("moderator"),
        "canSubmitAxisScreenshot":admin || role.is_some(),
    }))
    .into_response();
    response
        .headers_mut()
        .insert("cache-control", HeaderValue::from_static("no-store"));
    response
}

pub(crate) fn router(production: bool, telemetry: Arc<Telemetry>) -> Router {
    Router::new()
        .route(
            "/api/auth/me",
            get(me)
                .options(http::options)
                .fallback(http::method_not_allowed),
        )
        .route("/api/auth/me/", any(http::trailing))
        .with_state(Arc::new(SessionReader {
            signing: signing_key(production),
            telemetry,
            pending: Arc::new(Semaphore::new(8)),
        }))
}
