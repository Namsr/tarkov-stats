use super::{Ui, language};
use axum::{
    body::Body,
    http::{HeaderMap, HeaderValue, Method, Request, StatusCode, Uri},
    response::{IntoResponse, Response},
};
use percent_encoding::percent_decode_str;

pub(crate) async fn brand_asset(request: Request<Body>) -> Response {
    let (mime, bytes): (_, &'static [u8]) = match request.uri().path() {
        "/favicon.ico" => (
            "image/x-icon",
            include_bytes!("../../../../app/favicon.ico"),
        ),
        "/icon.svg" => ("image/svg+xml", include_bytes!("../../../../app/icon.svg")),
        "/tarkovstats-logo.svg" => (
            "image/svg+xml",
            include_bytes!("../../../../public/tarkovstats-logo.svg"),
        ),
        "/untar-perks-v1.webp" => (
            "image/webp",
            include_bytes!("../../../../public/untar-perks-v1.webp"),
        ),
        "/header-icons.svg" => (
            "image/svg+xml",
            include_bytes!("../../../../public/header-icons.svg"),
        ),
        _ => return StatusCode::NOT_FOUND.into_response(),
    };
    (
        [
            ("content-type", mime),
            ("cache-control", "public, max-age=3600"),
            ("x-content-type-options", "nosniff"),
        ],
        bytes,
    )
        .into_response()
}

// Preserve the production Next redirect (including legacy bookmarks and
// query order), using only the already matched local path.
pub(crate) async fn average_alias(method: Method, uri: Uri) -> Response {
    let Some(suffix) = uri.path().strip_prefix("/average") else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let mut location = format!("/population{suffix}");
    if let Some(query) = uri.query() {
        location.push('?');
        location.push_str(query);
    }
    let Ok(value) = HeaderValue::from_str(&location) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let Ok(refresh) = HeaderValue::from_str(&format!("0;url={location}")) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let body = if method == Method::HEAD {
        Body::empty()
    } else {
        Body::from(location)
    };
    let mut response = Response::new(body);
    *response.status_mut() = StatusCode::PERMANENT_REDIRECT;
    response.headers_mut().insert("location", value);
    response.headers_mut().insert("refresh", refresh);
    response
}

fn wants_html(headers: &HeaderMap) -> bool {
    headers
        .get_all("accept")
        .iter()
        .filter_map(|line| line.to_str().ok())
        .flat_map(|line| line.split(','))
        .any(|entry| {
            let mut pieces = entry.trim().split(';');
            let mime = pieces.next().unwrap_or("").trim();
            (mime.eq_ignore_ascii_case("text/html")
                || mime.eq_ignore_ascii_case("application/xhtml+xml"))
                && !pieces.any(|part| {
                    part.trim().split_once('=').is_some_and(|(key, value)| {
                        key.trim().eq_ignore_ascii_case("q")
                            && value
                                .trim()
                                .parse::<f32>()
                                .is_ok_and(|weight| weight <= 0.0)
                    })
                })
        })
}

fn is_document_path(raw: &str) -> bool {
    let Ok(path) = percent_decode_str(raw).decode_utf8() else {
        return false;
    };
    let first = path
        .strip_prefix('/')
        .and_then(|path| path.split('/').next())
        .unwrap_or_default();
    let last = path
        .trim_end_matches('/')
        .rsplit('/')
        .next()
        .unwrap_or_default();
    !first.is_empty()
        && first != "api"
        && first != "healthz"
        && !first.starts_with(['_', '.'])
        && !last.is_empty()
        && !last.contains('.')
}

pub(crate) async fn missing(ui: Ui, request: Request<Body>) -> Response {
    let method = request.method();
    if !matches!(*method, Method::GET | Method::HEAD)
        || !is_document_path(request.uri().path())
        || !wants_html(request.headers())
    {
        return StatusCode::NOT_FOUND.into_response();
    }
    let mut response = if method == Method::HEAD {
        (
            [("content-type", "text/html; charset=utf-8")],
            Body::empty(),
        )
            .into_response()
    } else {
        let lang = language(request.headers());
        let package = format!("_rust/arena/{}", ui.hash);
        leptos_axum::render_app_to_stream_with_context(
            || {},
            move || tarkov_ui::app::not_found_document(lang, package.clone()),
        )(request)
        .await
    };
    *response.status_mut() = StatusCode::NOT_FOUND;
    response
        .headers_mut()
        .insert("cache-control", HeaderValue::from_static("no-store"));
    response.headers_mut().insert(
        "vary",
        HeaderValue::from_static("Accept, Cookie, Accept-Language"),
    );
    response
        .headers_mut()
        .insert("x-robots-tag", HeaderValue::from_static("noindex"));
    response
}
