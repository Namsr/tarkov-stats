use super::{Ui, browser::StyledPage, language};
use crate::config::Config;
use axum::{
    body::Body,
    extract::{Path, State},
    http::{HeaderMap, HeaderValue, Method, Request, StatusCode},
    response::{IntoResponse, Response},
};
use std::env;

#[derive(Clone)]
pub(super) struct Compare {
    config: Config,
    bundle: StyledPage,
}
impl Compare {
    pub(super) fn start(config: &Config) -> Result<Self, String> {
        if !profile_consumers_native() {
            return Err(
                "Compare SSR requires native profile, cohort, risk and progression APIs".into(),
            );
        }
        let bundle = StyledPage::load(
            "compare",
            "Compare",
            "RUST_COMPARE_UI_ASSETS",
            "public/_rust/client/compare",
            &[],
        )?;
        Ok(Self {
            config: config.clone(),
            bundle,
        })
    }
}

pub(super) fn profile_consumers_native() -> bool {
    let true_in_env = |name| env::var(name).as_deref() == Ok("true");
    let native_in_env = |name| env::var(name).as_deref() == Ok("web:3001");
    [
        "RUST_REGULAR_PROFILE_API_ENABLED",
        "RUST_PVE_PROFILE_API_ENABLED",
        "RUST_ARENA_PROFILE_API_ENABLED",
        "RUST_SEASONAL_PROFILE_API_ENABLED",
        "RUST_PERSISTENT_COHORT_API_ENABLED",
    ]
    .into_iter()
    .all(true_in_env)
        && native_in_env("ARENA_COHORT_API_UPSTREAM")
        && native_in_env("PLAYER_RISK_API_UPSTREAM")
        && (native_in_env("PROGRESSION_TIMELINE_API_UPSTREAM")
            || true_in_env("RUST_PROGRESSION_TIMELINE_ENABLED"))
}

pub(crate) async fn page(State(ui): State<Ui>, request: Request<Body>) -> Response {
    let Some(compare) = ui.compare else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    let lang = language(request.headers());
    let return_to = request
        .uri()
        .path_and_query()
        .map(|value| value.as_str())
        .filter(|value| value.len() <= 2048)
        .unwrap_or("/compare")
        .to_owned();
    let package = format!("_rust/arena/{}", ui.hash);
    let (client_path, style_path) = compare.bundle.paths("compare");
    let seasonal_cycle = compare
        .config
        .available_cycle
        .as_ref()
        .filter(|cycle| compare.config.readable(cycle, crate::now_ms()))
        .cloned();
    let mut response = if request.method() == Method::HEAD {
        (
            [("content-type", "text/html; charset=utf-8")],
            Body::empty(),
        )
            .into_response()
    } else {
        leptos_axum::render_app_to_stream_with_context(
            || {},
            move || {
                tarkov_ui::app::compare_document(
                    lang,
                    package.clone(),
                    return_to.clone(),
                    client_path.clone(),
                    style_path.clone(),
                    seasonal_cycle.clone(),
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

pub(crate) async fn script(
    State(ui): State<Ui>,
    Path(version): Path<String>,
    headers: HeaderMap,
) -> Response {
    asset(ui, &version, &headers, false)
}

pub(crate) async fn style(
    State(ui): State<Ui>,
    Path(version): Path<String>,
    headers: HeaderMap,
) -> Response {
    asset(ui, &version, &headers, true)
}

fn asset(ui: Ui, version: &str, headers: &HeaderMap, css: bool) -> Response {
    let Some(compare) = ui.compare else {
        return StatusCode::NOT_FOUND.into_response();
    };
    compare.bundle.respond(
        version,
        headers,
        if css { "compare.css" } else { "compare.js" },
    )
}
