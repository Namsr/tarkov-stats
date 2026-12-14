use super::{Reply, Submit, deny, is_json, read_bounded, recognize, response, user};
use crate::{
    auth_callback::cookie,
    axis_access::{allowed_mutation_origin, can_moderate},
    axis_match_edits::{self, Actor, Edited},
    axis_ocr_context::{self, UploadRoster},
    config::trim,
    http,
};
use axum::{
    Router,
    extract::{Request, State},
    http::StatusCode,
    response::Response,
    routing::{any, post},
};
use rusqlite::{Connection, OpenFlags};
use serde_json::Value;
use std::sync::Arc;

fn invalid() -> Reply {
    deny(StatusCode::BAD_REQUEST, "invalid_match_stats")
}
fn missing() -> Reply {
    deny(StatusCode::SERVICE_UNAVAILABLE, "stats_unavailable")
}
fn allowed(path: &std::path::Path, sub: &str) -> bool {
    Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .ok()
    .is_some_and(|db| can_moderate(&db, sub))
}
fn process(state: &Submit, token: &str, input: &Value) -> Reply {
    let Some(number) = input["matchNumber"]
        .as_f64()
        .filter(|n| n.fract() == 0. && (1.0..=9_007_199_254_740_991.0).contains(n))
        .map(|n| n as i64)
    else {
        return invalid();
    };
    let upload = input["photo"]["data"].as_str();
    let edit = if let Some(encoded) = upload {
        let photo_request = &input["photo"];
        // Verify the mutation envelope before spending a CPU slot on native OCR.
        if !axis_match_edits::valid_review_request(input) || photo_request.get("expected").is_none()
        {
            return invalid();
        }
        let roster = match axis_ocr_context::for_upload(&state.archive, &state.players, number) {
            Ok(UploadRoster::Found(people)) => people,
            Ok(UploadRoster::Unsupported) => {
                return deny(
                    StatusCode::UNPROCESSABLE_ENTITY,
                    "screenshot_match_mismatch",
                );
            }
            Ok(UploadRoster::Missing) => return invalid(),
            Err(_) => return missing(),
        };
        let (photo, result) = match recognize(state, encoded) {
            Ok(v) => v,
            Err((StatusCode::BAD_REQUEST, _)) => return invalid(),
            Err((StatusCode::SERVICE_UNAVAILABLE, _)) => return missing(),
            Err(reply) => return reply,
        };
        let Ok(result) = serde_json::to_value(result) else {
            return missing();
        };
        let Some(edit) = axis_match_edits::with_reviewed_photo(input, photo, &roster, &result)
        else {
            return deny(
                StatusCode::UNPROCESSABLE_ENTITY,
                "screenshot_match_mismatch",
            );
        };
        edit
    } else {
        let Some(edit) = axis_match_edits::parse(input) else {
            return invalid();
        };
        edit
    };
    let Some(session) = user(state, token) else {
        return deny(StatusCode::UNAUTHORIZED, "Forbidden");
    };
    let name = trim(&session.name);
    let name = (!name.is_empty() && name != session.email && name.encode_utf16().count() <= 200)
        .then(|| name.to_owned());
    let admin = state.admin.as_deref() == Some(session.sub.as_str());
    let actor = Actor {
        sub: session.sub,
        name,
    };
    match axis_match_edits::execute(&state.archive, &actor, admin, edit, crate::now_ms(), false) {
        Edited::Applied(value) => (StatusCode::OK, value),
        Edited::Invalid => invalid(),
        Edited::Conflict => deny(StatusCode::CONFLICT, "stats_conflict"),
        Edited::Forbidden => deny(StatusCode::FORBIDDEN, "Forbidden"),
        Edited::Unavailable => missing(),
    }
}
async fn route(State(state): State<Arc<Submit>>, request: Request) -> Response {
    let Some((token, actor)) = cookie(request.headers(), "session")
        .and_then(|token| user(&state, &token).map(|actor| (token, actor)))
    else {
        return response(deny(StatusCode::UNAUTHORIZED, "Unauthorized"));
    };
    let Ok(permit) = state.pending.clone().try_acquire_owned() else {
        return response(missing());
    };
    if state.admin.as_deref() != Some(&actor.sub) {
        let path = state.archive.clone();
        let allowed = tokio::task::spawn_blocking(move || allowed(&path, &actor.sub))
            .await
            .unwrap_or(false);
        if !allowed {
            return response(deny(StatusCode::FORBIDDEN, "Forbidden"));
        }
    }
    if !is_json(request.headers()) {
        return response(deny(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "Content-Type must be application/json",
        ));
    }
    if !allowed_mutation_origin(request.headers(), state.origin.as_ref()) {
        return response(deny(StatusCode::FORBIDDEN, "Invalid origin"));
    }
    let bytes = match read_bounded(request).await {
        Ok(bytes) => bytes,
        Err((StatusCode::SERVICE_UNAVAILABLE, _)) => return response(missing()),
        Err(reply) => return response(reply),
    };
    let Ok(input) =
        serde_json::from_slice::<Value>(bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&bytes))
    else {
        return response(invalid());
    };
    drop(bytes);
    let work = tokio::task::spawn_blocking(move || {
        let _admission = permit;
        process(&state, &token, &input)
    })
    .await;
    response(work.unwrap_or_else(|_| missing()))
}
pub(super) fn router(state: Arc<Submit>) -> Router {
    Router::new()
        .route(
            "/api/admin/axis-league/match-stats",
            post(route)
                .options(crate::axis_access::options_post)
                .fallback(http::method_not_allowed),
        )
        .route("/api/admin/axis-league/match-stats/", any(http::trailing))
        .with_state(state)
}
