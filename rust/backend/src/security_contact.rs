//! Public security disclosure contact, independent of Next's rewrite.
use crate::{config, http};
use axum::{
    Router,
    extract::State,
    http::{HeaderValue, header},
    response::{IntoResponse, Response},
    routing::{any, get},
};
use std::sync::Arc;

const DEFAULT_CONTACT: &str = "namsrr@protonmail.com";

fn contact(raw: &str) -> &str {
    let candidate = config::trim(raw);
    let normalized = if candidate
        .get(..7)
        .is_some_and(|p| p.eq_ignore_ascii_case("mailto:"))
    {
        config::trim(&candidate[7..])
    } else {
        candidate
    };
    if normalized.is_empty() || normalized.chars().any(char::is_control) {
        DEFAULT_CONTACT
    } else {
        normalized
    }
}

pub fn router() -> Router {
    let raw = std::env::var("SECURITY_TXT_CONTACT").unwrap_or_default();
    let contact = contact(&raw);
    let body: Arc<str> = format!(
        "Contact: mailto:{contact}\n\
         Expires: 2027-06-25T00:00:00.000Z\n\
         Preferred-Languages: en, ru\n\
         Canonical: https://tarkovstats.ru/.well-known/security.txt\n\
         Canonical: https://tarkovstats.online/.well-known/security.txt\n"
    )
    .into();
    Router::new()
        .route(
            "/.well-known/security.txt",
            get(read)
                .options(http::options)
                .fallback(http::method_not_allowed),
        )
        .route(
            "/api/security-txt",
            get(read)
                .options(http::options)
                .fallback(http::method_not_allowed),
        )
        .route("/.well-known/security.txt/", any(http::trailing))
        .route("/api/security-txt/", any(http::trailing))
        .with_state(body)
}

async fn read(State(body): State<Arc<str>>) -> Response {
    let mut response = body.to_string().into_response();
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("public, max-age=86400"),
    );
    response
}
