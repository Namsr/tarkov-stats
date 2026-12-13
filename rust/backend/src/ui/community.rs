use super::{Ui, browser::Module, language};
use crate::config::Config;
use axum::{
    body::Body,
    extract::{Path, State},
    http::{HeaderMap, HeaderValue, Method, Request, StatusCode},
    response::{IntoResponse, Response},
};
use tarkov_ui::app::CommunityFeatures;

#[derive(Clone)]
pub(super) struct Community {
    seasonal: bool,
    review: bool,
    asset: Option<Module>,
}
impl Community {
    pub(super) fn start(config: &Config) -> Result<Self, String> {
        let seasonal = crate::seasonal_helper::enabled(config);
        let review = crate::helper_reviews::enabled();
        let asset = (seasonal || review)
            .then(|| {
                Module::load(
                    "community",
                    "Community",
                    "RUST_COMMUNITY_UI_ASSETS",
                    "public/_rust/client/community",
                )
            })
            .transpose()?;
        Ok(Self {
            seasonal,
            review,
            asset,
        })
    }
}

pub(crate) async fn page(State(ui): State<Ui>, request: Request<Body>) -> Response {
    let Some(community) = ui.community else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    let lang = language(request.headers());
    let package = format!("_rust/arena/{}", ui.hash);
    let return_to = request
        .uri()
        .path_and_query()
        .map(|value| value.as_str())
        .filter(|value| value.len() <= 2048)
        .unwrap_or("/community")
        .to_owned();
    let features = CommunityFeatures {
        seasonal: community.seasonal,
        review: community.review,
        client_path: community
            .asset
            .as_ref()
            .map(|module| module.path("community")),
    };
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
                tarkov_ui::app::community_document(
                    lang,
                    package.clone(),
                    return_to.clone(),
                    features.clone(),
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
    let Some(module) = ui.community.as_ref().and_then(|state| state.asset.as_ref()) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    module.respond(&version, &headers)
}
