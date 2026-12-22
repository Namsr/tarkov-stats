use super::{Ui, browser::StyledPage, compare_page::profile_consumers_native, language};
use axum::{
    body::Body,
    extract::{Path, State},
    http::{HeaderMap, HeaderValue, Method, Request, StatusCode},
    response::{IntoResponse, Response},
};
use std::env;

const HERO: [&str; 4] = [
    "hero-480.webp",
    "hero-768.webp",
    "hero-1280.webp",
    "hero-1920.webp",
];

pub(super) fn start() -> Result<StyledPage, String> {
    if !profile_consumers_native()
        || env::var("HOME_COVERAGE_API_UPSTREAM").as_deref() != Ok("web:3001")
        || env::var("LEADERBOARD_ENABLED").as_deref() == Ok("false")
    {
        return Err("Home SSR requires native profile, cohort, risk, progression, coverage and leaderboard APIs".into());
    }
    StyledPage::load(
        "home",
        "Home",
        "RUST_HOME_UI_ASSETS",
        "public/_rust/client/home",
        &HERO,
    )
}

pub(crate) async fn page(State(ui): State<Ui>, request: Request<Body>) -> Response {
    let Some(home) = ui.home else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    let mut response = if request.method() == Method::HEAD {
        (
            [("content-type", "text/html; charset=utf-8")],
            Body::empty(),
        )
            .into_response()
    } else {
        let lang = language(request.headers());
        let return_to = request
            .uri()
            .path_and_query()
            .map(|value| value.as_str())
            .filter(|value| value.len() <= 2048)
            .unwrap_or("/")
            .to_owned();
        let package = format!("_rust/arena/{}", ui.hash);
        let (script, style) = home.paths("home");
        let assets = home.directory("home");
        leptos_axum::render_app_to_stream_with_context(
            || {},
            move || {
                tarkov_ui::app::home_document(
                    lang,
                    package.clone(),
                    return_to.clone(),
                    script.clone(),
                    style.clone(),
                    assets.clone(),
                )
            },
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

// Reuse the real search UI (already in the home bundle) on demand, rather than loading it on every page.
pub(crate) async fn header_search(State(ui): State<Ui>) -> Response {
    let Some(home) = ui.home else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let (script, _) = home.paths("home");
    let mut res = axum::response::Redirect::temporary(&script).into_response();
    res.headers_mut()
        .insert("cache-control", HeaderValue::from_static("no-store"));
    res
}

pub(crate) async fn asset(
    State(ui): State<Ui>,
    Path((version, name)): Path<(String, String)>,
    headers: HeaderMap,
) -> Response {
    ui.home.map_or_else(
        || StatusCode::NOT_FOUND.into_response(),
        |home| home.respond(&version, &headers, &name),
    )
}
