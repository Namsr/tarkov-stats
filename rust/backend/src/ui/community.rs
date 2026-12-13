use super::{Asset, Ui, asset_response, hash, language};
use crate::config::Config;
use axum::{
    body::{Body, Bytes},
    extract::{Path, State},
    http::{HeaderMap, HeaderValue, Method, Request, StatusCode},
    response::{IntoResponse, Response},
};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{io::Read, path::PathBuf};
use tarkov_ui::app::CommunityFeatures;

#[derive(Clone)]
pub(super) struct Community {
    seasonal: bool,
    review: bool,
    asset: Option<(String, Asset)>,
}
#[derive(Deserialize)]
struct Manifest {
    version: u8,
    hash: String,
    bytes: usize,
}

impl Community {
    pub(super) fn start(config: &Config) -> Result<Self, String> {
        let seasonal = crate::seasonal_helper::enabled(config);
        let review = crate::helper_reviews::enabled();
        let asset = (seasonal || review).then(load).transpose()?;
        Ok(Self {
            seasonal,
            review,
            asset,
        })
    }
}

fn load() -> Result<(String, Asset), String> {
    let root = PathBuf::from(
        std::env::var("RUST_COMMUNITY_UI_ASSETS")
            .unwrap_or_else(|_| "public/_rust/client/community".into()),
    );
    let missing = |_| "Community browser module is unavailable".to_owned();
    let mut encoded = Vec::new();
    std::fs::File::open(root.join("manifest.json"))
        .map_err(missing)?
        .take(4097)
        .read_to_end(&mut encoded)
        .map_err(missing)?;
    if encoded.len() > 4096 {
        return Err("Community browser manifest exceeds its limit".into());
    }
    let manifest: Manifest = serde_json::from_slice(&encoded)
        .map_err(|_| "invalid Community browser manifest".to_owned())?;
    if manifest.version != 1 || !hash(&manifest.hash) || !(1..=1048576).contains(&manifest.bytes) {
        return Err("invalid Community browser manifest".into());
    }
    let mut body = Vec::new();
    std::fs::File::open(root.join(&manifest.hash).join("community.js"))
        .map_err(missing)?
        .take(manifest.bytes as u64 + 1)
        .read_to_end(&mut body)
        .map_err(missing)?;
    if body.len() != manifest.bytes || format!("{:x}", Sha256::digest(&body)) != manifest.hash {
        return Err("Community browser asset checksum mismatch".into());
    }
    let etag = HeaderValue::from_str(&format!("{:?}", manifest.hash))
        .map_err(|_| "invalid Community browser manifest".to_owned())?;
    Ok((
        manifest.hash,
        Asset {
            body: Bytes::from(body),
            kind: "text/javascript; charset=utf-8",
            etag,
        },
    ))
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
            .map(|(hash, _)| format!("/_rust/client/community/{hash}/community.js")),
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
    let Some((_, asset)) = ui
        .community
        .as_ref()
        .and_then(|state| state.asset.as_ref())
        .filter(|(hash, _)| *hash == version)
    else {
        return StatusCode::NOT_FOUND.into_response();
    };
    asset_response(asset, &headers)
}
