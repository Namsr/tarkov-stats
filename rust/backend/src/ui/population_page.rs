use super::{Ui, browser::StyledPage, language};
use crate::config::Config;
use axum::{
    body::Body,
    extract::{Path, State},
    http::{HeaderMap, HeaderValue, Method, Request, StatusCode},
    response::{IntoResponse, Response},
};
use serde_json::json;

#[derive(Clone)]
pub(super) struct Population {
    config: Config,
    bundle: StyledPage,
}
impl Population {
    pub(super) fn start(arena_enabled: bool, config: &Config) -> Result<Self, String> {
        if !arena_enabled {
            return Err("Population SSR needs the existing native Arena document".into());
        }
        let bundle = StyledPage::load(
            "population",
            "Population",
            "RUST_POPULATION_UI_ASSETS",
            "public/_rust/client/population",
            &[],
        )?;
        Ok(Self {
            config: config.clone(),
            bundle,
        })
    }
}

fn selected_cycle(config: &Config, query: Option<&str>) -> Option<String> {
    let mut scoped = url::form_urlencoded::parse(query.unwrap_or_default().as_bytes())
        .filter_map(|(name, value)| (name == "cycle").then_some(value));
    let first = scoped.next();
    // In contrast to /player, population treated repeated cycle values as an
    // invalid historical request, not as the currently active cycle.
    if scoped.next().is_some() {
        return None;
    }
    config
        .available_cycle
        .as_ref()
        .filter(|cycle| {
            config.ready(cycle, crate::now_ms())
                && first.is_none_or(|value| value.is_empty() || value == cycle.as_str())
        })
        .cloned()
}

pub(crate) async fn default_page(State(ui): State<Ui>, request: Request<Body>) -> Response {
    page(ui, "regular", false, request).await
}

pub(crate) async fn mode_page(
    State(ui): State<Ui>,
    Path(mode): Path<String>,
    request: Request<Body>,
) -> Response {
    let mode = match mode.as_str() {
        "regular" => "regular",
        "pve" => "pve",
        "pvp-season" => "seasonal",
        _ => return StatusCode::NOT_FOUND.into_response(),
    };
    page(ui, mode, true, request).await
}

async fn page(ui: Ui, mode: &str, level_bands: bool, request: Request<Body>) -> Response {
    let Some(pop) = ui.population else {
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
            .unwrap_or("/population")
            .to_owned();
        let package = format!("_rust/arena/{}", ui.hash);
        let (script, css) = pop.bundle.paths("population");
        let label = if request.uri().path().starts_with("/population") {
            "nav.population"
        } else {
            "nav.average"
        };
        let mut initial = json!({"mode":mode, "levelBands":level_bands, "nativeArena":true});
        if mode == "seasonal" {
            if let Some(cycle) = selected_cycle(&pop.config, request.uri().query()) {
                initial["cycleId"] = json!(cycle);
                initial["seasonalCycleId"] = json!(cycle);
            }
        } else if level_bands && let Some(cycle) = pop.config.available_cycle.as_ref() {
            initial["seasonalCycleId"] = json!(cycle);
        }
        let initial = initial.to_string().replace('<', "\\u003c");
        leptos_axum::render_app_to_stream_with_context(
            || {},
            move || {
                tarkov_ui::app::population_document(
                    lang,
                    package.clone(),
                    return_to.clone(),
                    script.clone(),
                    css.clone(),
                    initial.clone(),
                    label.to_owned(),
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

pub(crate) async fn asset(
    State(ui): State<Ui>,
    Path((version, name)): Path<(String, String)>,
    headers: HeaderMap,
) -> Response {
    ui.population.map_or_else(
        || StatusCode::NOT_FOUND.into_response(),
        |pop| pop.bundle.respond(&version, &headers, &name),
    )
}
