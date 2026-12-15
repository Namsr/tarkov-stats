use super::{Ui, browser::Module, language};
use axum::{
    body::Body,
    extract::{Path, State},
    http::{HeaderMap, HeaderValue, Method, Request, StatusCode},
    response::{IntoResponse, Response},
};
use std::env;

pub(super) fn start() -> Result<Module, String> {
    let production = env::var("NODE_ENV").as_deref() == Ok("production");
    if crate::auth_callback::signing_key(production).is_none()
        || env::var("RUST_FAVORITE_STATS_API_ENABLED").as_deref() != Ok("true")
    {
        return Err("Account SSR requires native sessions and favorites statistics".into());
    }
    Module::load(
        "account",
        "Account",
        "RUST_ACCOUNT_UI_ASSETS",
        "public/_rust/client/account",
    )
}

pub(crate) async fn page(State(ui): State<Ui>, request: Request<Body>) -> Response {
    let Some(account) = ui.account else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let mut response = if request.method() == Method::HEAD {
        (
            [("content-type", "text/html; charset=utf-8")],
            Body::empty(),
        )
            .into_response()
    } else {
        // The HTML shell has no subject or favorites. Only the authenticated
        // same-origin APIs may return them, after the client mounts.
        let lang = language(request.headers());
        let return_to = request
            .uri()
            .path_and_query()
            .map(|value| value.as_str())
            .filter(|value| value.len() <= 2048)
            .unwrap_or("/profile")
            .to_owned();
        let package = format!("_rust/arena/{}", ui.hash);
        let script = account.path("account");
        leptos_axum::render_app_to_stream_with_context(
            || {},
            move || {
                tarkov_ui::app::account_document(
                    lang,
                    package.clone(),
                    return_to.clone(),
                    script.clone(),
                )
            },
        )(request)
        .await
    };
    response.headers_mut().insert(
        "cache-control",
        HeaderValue::from_static("private, no-store"),
    );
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
    ui.account.map_or_else(
        || StatusCode::NOT_FOUND.into_response(),
        |account| account.respond(&version, &headers),
    )
}
