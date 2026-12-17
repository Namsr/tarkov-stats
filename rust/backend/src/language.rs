//! Same-site language preference; no session, persistence or Next middleware.
use crate::config;
use axum::{
    extract::RawQuery,
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use chrono::{Duration, Utc};
use url::Url;

fn local_path(value: &str) -> Option<String> {
    if !value.starts_with('/')
        || value.starts_with("//")
        || value.bytes().any(|b| b <= b' ' || b == 0x7f || b == b'\\')
    {
        return None;
    }
    let base = Url::parse("https://local.invalid").ok()?;
    let parsed = base.join(value).ok()?;
    let path = parsed.path();
    // Reject a new authority after normalization, and prevent redirect loops.
    if parsed.origin() != base.origin()
        || path.starts_with("//")
        || path.strip_suffix('/').unwrap_or(path) == "/api/language"
    {
        return None;
    }
    let mut result = path.to_owned();
    for (separator, part) in [('?', parsed.query()), ('#', parsed.fragment())] {
        if let Some(part) = part.filter(|part| !part.is_empty()) {
            result.push(separator);
            result.push_str(part);
        }
    }
    Some(result)
}

fn referred_path(headers: &HeaderMap) -> Option<String> {
    let referer = headers.get(header::REFERER)?.to_str().ok()?;
    let parsed = Url::parse(referer).ok()?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return None;
    }
    let host = parsed.host_str()?;
    let request_host = headers.get(header::HOST)?.to_str().ok()?;
    let same_host = if let Some(port) = parsed.port() {
        request_host == format!("{host}:{port}")
    } else {
        request_host == host
    };
    if !same_host {
        return None;
    }
    let path = parsed.path();
    local_path(&match parsed.query().filter(|q| !q.is_empty()) {
        Some(query) => format!("{path}?{query}"),
        None => path.to_owned(),
    })
}

pub async fn get(RawQuery(raw): RawQuery, headers: HeaderMap) -> Response {
    let params = config::query(raw.as_deref().unwrap_or(""));
    let Some(lang @ ("en" | "ru")) = params.get("lang").map(String::as_str) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let location = params
        .get("returnTo")
        .and_then(|value| local_path(value))
        .or_else(|| referred_path(&headers))
        .and_then(|path| HeaderValue::from_str(&path).ok())
        .unwrap_or(HeaderValue::from_static("/"));
    let expires = (Utc::now() + Duration::days(365)).format("%a, %d %b %Y %H:%M:%S GMT");
    let cookie = HeaderValue::from_str(&format!(
        "lang={lang}; Path=/; Expires={expires}; Max-Age=31536000; SameSite=lax"
    ))
    .expect("static language enum and ASCII RFC 7231 date");
    let mut response = StatusCode::SEE_OTHER.into_response();
    response.headers_mut().insert(header::LOCATION, location);
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-store"),
    );
    response.headers_mut().insert(header::SET_COOKIE, cookie);
    response
}
