use crate::{
    auth_callback::{cookie, signing_key},
    auth_me::verify,
};
use axum::{
    Json,
    http::{HeaderMap, HeaderValue, StatusCode},
    response::{IntoResponse, Response},
};
use ring::hmac;
use serde_json::Value;
use std::env;

pub(crate) struct AdminAuth {
    key: Option<hmac::Key>,
    subject: Option<String>,
}
impl AdminAuth {
    pub(crate) fn new() -> Self {
        Self {
            key: signing_key(env::var("NODE_ENV").as_deref() == Ok("production")),
            subject: env::var("ADMIN_GOOGLE_SUB")
                .ok()
                .filter(|value| !value.is_empty()),
        }
    }

    pub(crate) fn require(&self, headers: &HeaderMap, now: i64) -> Result<(), StatusCode> {
        let user = self
            .key
            .as_ref()
            .and_then(|key| {
                let token = cookie(headers, "session")?;
                verify(key, &token, now / 1000)
            })
            .ok_or(StatusCode::UNAUTHORIZED)?;
        if self.subject.as_deref() == Some(&user.sub) {
            Ok(())
        } else {
            Err(StatusCode::FORBIDDEN)
        }
    }
}

pub(crate) fn respond(status: StatusCode, data: Value) -> Response {
    let mut res = (status, Json(data)).into_response();
    res.headers_mut()
        .insert("cache-control", HeaderValue::from_static("no-store"));
    res.headers_mut()
        .insert("x-robots-tag", HeaderValue::from_static("noindex"));
    res
}
