use super::{Ui, browser::Module, language};
use crate::admin_access::AdminAuth;
use axum::{
    body::Body,
    extract::{Path, State},
    http::{HeaderMap, HeaderValue, Method, Request, StatusCode},
    response::{IntoResponse, Response},
};
use std::sync::Arc;
use url::Url;

#[derive(Clone)]
pub(super) struct Support {
    bundle: Module,
    github: String,
    discord: String,
    auth: Arc<AdminAuth>,
}

fn public_link(env: &str, hosts: &[&str]) -> Result<String, String> {
    let raw = std::env::var(env).unwrap_or_default();
    let value = Url::parse(&raw).ok().filter(|url| {
        raw.len() <= 512
            && url.scheme() == "https"
            && url.host_str().is_some_and(|host| hosts.contains(&host))
            && url.username().is_empty()
            && url.password().is_none()
            && url.port().is_none()
            && url.path() != "/"
            && url.query().is_none()
            && url.fragment().is_none()
    });
    value
        .map(|url| url.to_string())
        .ok_or_else(|| format!("Support SSR requires a valid public link in {env}"))
}

impl Support {
    pub(super) fn start() -> Result<Self, String> {
        let github = public_link("RUST_SUPPORT_GITHUB_URL", &["github.com"])?;
        let discord = public_link("RUST_SUPPORT_DISCORD_URL", &["discord.gg", "discord.com"])?;
        let bundle = Module::load(
            "support",
            "Support",
            "RUST_SUPPORT_UI_ASSETS",
            "public/_rust/client/support",
        )?;
        Ok(Self {
            bundle,
            github,
            discord,
            auth: Arc::new(AdminAuth::new()),
        })
    }
}

pub(crate) async fn page(State(ui): State<Ui>, request: Request<Body>) -> Response {
    let Some(support) = ui.support else {
        return StatusCode::NOT_FOUND.into_response();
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
            .unwrap_or("/support")
            .to_owned();
        let package = format!("_rust/arena/{}", ui.hash);
        let script = support.bundle.path("support");
        let editor = support
            .auth
            .require(request.headers(), crate::now_ms())
            .is_ok();
        leptos_axum::render_app_to_stream_with_context(
            || {},
            move || {
                tarkov_ui::app::support_document(
                    lang,
                    package.clone(),
                    return_to.clone(),
                    script.clone(),
                    support.github.clone(),
                    support.discord.clone(),
                    editor,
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
    ui.support.map_or_else(
        || StatusCode::NOT_FOUND.into_response(),
        |support| support.bundle.respond(&version, &headers),
    )
}
