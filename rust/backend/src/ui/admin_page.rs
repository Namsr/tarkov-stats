use super::{Ui, browser::Module, language};
use crate::admin_access::AdminAuth;
use axum::{
    body::Body,
    extract::{Path, State},
    http::{HeaderMap, HeaderValue, Method, Request, StatusCode},
    response::{IntoResponse, Response},
};
use std::{env, path::PathBuf, sync::Arc};

#[derive(Clone)]
pub(super) struct Admin {
    bundle: Module,
    auth: Arc<AdminAuth>,
}

fn enabled(name: &str) -> bool {
    env::var(name).as_deref() == Ok("true")
}

fn has_native_moderation() -> bool {
    cfg!(all(feature = "axis-ocr-onnx", feature = "axis-ocr-vips"))
        && enabled("RUST_AXIS_MATCH_STATS_API_ENABLED")
        && enabled("RUST_AXIS_SUBMISSION_API_ENABLED")
        && ["AXIS_NATIVE_VIPS_LIBRARY", "AXIS_NATIVE_ONNX_LIBRARY"]
            .iter()
            .all(|name| {
                env::var_os(name)
                    .map(PathBuf::from)
                    .is_some_and(|p| p.is_file())
            })
        && env::var_os("AXIS_NATIVE_OCR_ASSETS")
            .map(PathBuf::from)
            .is_some_and(|p| p.is_dir())
}

impl Admin {
    pub(super) fn start() -> Result<Self, String> {
        let production = env::var("NODE_ENV").as_deref() == Ok("production");
        if crate::auth_callback::signing_key(production).is_none()
            || env::var("ADMIN_GOOGLE_SUB")
                .ok()
                .is_none_or(|subject| subject.is_empty())
            || !enabled("RUST_ADMIN_BANS_API_ENABLED")
        {
            return Err("Admin SSR requires configured native admin access and bans".into());
        }
        // A debug-only fixture may rehearse read tabs without loading OCR. A
        // released server must not mount the page over an incomplete toolchain.
        let read_fixture = cfg!(debug_assertions) && env::var("NODE_ENV").as_deref() == Ok("test");
        if !read_fixture && !has_native_moderation() {
            return Err("Admin SSR requires the configured native AXIS moderation runtime".into());
        }
        let bundle = Module::load(
            "admin",
            "Admin",
            "RUST_ADMIN_UI_ASSETS",
            "public/_rust/client/admin",
        )?;
        Ok(Self {
            bundle,
            auth: Arc::new(AdminAuth::new()),
        })
    }
}

fn headers(mut response: Response) -> Response {
    response.headers_mut().insert(
        "cache-control",
        HeaderValue::from_static("private, no-store"),
    );
    response.headers_mut().insert(
        "x-robots-tag",
        HeaderValue::from_static("noindex, nofollow"),
    );
    response
        .headers_mut()
        .insert("vary", HeaderValue::from_static("Cookie, Accept-Language"));
    response
}

fn hidden() -> Response {
    headers(StatusCode::NOT_FOUND.into_response())
}

pub(crate) async fn page(State(ui): State<Ui>, request: Request<Body>) -> Response {
    let Some(admin) = ui.admin else {
        return hidden();
    };
    if admin
        .auth
        .require(request.headers(), crate::now_ms())
        .is_err()
    {
        return hidden();
    }
    let response = if request.method() == Method::HEAD {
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
            .unwrap_or("/admin")
            .to_owned();
        let package = format!("_rust/arena/{}", ui.hash);
        let script = admin.bundle.path("admin");
        leptos_axum::render_app_to_stream_with_context(
            || {},
            move || {
                tarkov_ui::app::admin_document(
                    lang,
                    package.clone(),
                    return_to.clone(),
                    script.clone(),
                )
            },
        )(request)
        .await
    };
    headers(response)
}

pub(crate) async fn asset(
    State(ui): State<Ui>,
    Path(version): Path<String>,
    request_headers: HeaderMap,
) -> Response {
    let Some(admin) = ui.admin else {
        return hidden();
    };
    if admin
        .auth
        .require(&request_headers, crate::now_ms())
        .is_err()
    {
        return hidden();
    }
    headers(admin.bundle.respond(&version, &request_headers))
}
