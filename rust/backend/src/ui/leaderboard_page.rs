use super::{Ui, language};
use axum::{
    body::Body,
    extract::{Path, State},
    http::{HeaderMap, HeaderValue, Method, Request, StatusCode},
    response::{IntoResponse, Response},
};

pub(crate) async fn page(State(ui): State<Ui>, request: Request<Body>) -> Response {
    let Some(module) = ui.leaderboard else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    let lang = language(request.headers());
    let package = format!("_rust/arena/{}", ui.hash);
    let return_to = request
        .uri()
        .path_and_query()
        .map(|value| value.as_str())
        .filter(|value| value.len() <= 2048)
        .unwrap_or("/leaderboard")
        .to_owned();
    let client_path = module.path("leaderboard");
    let mut response = if request.method() == Method::HEAD {
        (
            [("content-type", "text/html; charset=utf-8")],
            Body::empty(),
        )
            .into_response()
    } else {
        let handler = leptos_axum::render_app_to_stream_with_context(
            || {},
            move || {
                tarkov_ui::app::leaderboard_document(
                    lang,
                    package.clone(),
                    return_to.clone(),
                    client_path.clone(),
                )
            },
        );
        handler(request).await
    };
    response
        .headers_mut()
        .insert("cache-control", HeaderValue::from_static("no-store"));
    response
        .headers_mut()
        .insert("vary", HeaderValue::from_static("Cookie, Accept-Language"));
    response
}

pub(crate) async fn asset(
    State(ui): State<Ui>,
    Path(version): Path<String>,
    headers: HeaderMap,
) -> Response {
    let Some(module) = ui.leaderboard else {
        return StatusCode::NOT_FOUND.into_response();
    };
    module.respond(&version, &headers)
}
