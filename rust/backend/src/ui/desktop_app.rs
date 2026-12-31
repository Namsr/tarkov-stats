use super::{Ui, language};
use axum::{
    body::Body,
    extract::{Path, State},
    http::{HeaderValue, Method, Request, StatusCode},
    response::{IntoResponse, Response},
};

pub(crate) async fn page(State(ui): State<Ui>, request: Request<Body>) -> Response {
    let mut response = if request.method() == Method::HEAD {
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
            move || tarkov_ui::app::desktop_app_document(lang, package.clone()),
        )(request)
        .await
    };
    response
        .headers_mut()
        .insert("cache-control", HeaderValue::from_static("no-store"));
    response
        .headers_mut()
        .insert("vary", HeaderValue::from_static("Cookie, Accept-Language"));
    response
}

// The two original demo screenshots and poster come from tarkov-stats-app
// (README at 2145a8fc); the release installer and MP4 are never proxied.
pub(crate) async fn media(Path(name): Path<String>) -> Response {
    let (mime, bytes): (_, &'static [u8]) = match name.as_str() {
        "promo-preview.jpg" => ("image/jpeg", include_bytes!("app_media/promo-preview.jpg")),
        "journal.png" => ("image/png", include_bytes!("app_media/journal.png")),
        "raid-statistics.png" => ("image/png", include_bytes!("app_media/raid-statistics.png")),
        "page.css" => (
            "text/css; charset=utf-8",
            include_bytes!("app_media/page.css"),
        ),
        _ => return StatusCode::NOT_FOUND.into_response(),
    };
    (
        [
            ("content-type", mime),
            ("cache-control", "public, max-age=3600"),
        ],
        bytes,
    )
        .into_response()
}
