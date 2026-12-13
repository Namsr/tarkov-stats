use axum::{
    http::{HeaderValue, StatusCode},
    response::{IntoResponse, Response},
};
use rusqlite::Connection;

pub(crate) fn can_moderate(db: &Connection, id: &str) -> bool {
    let editor = db
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM axis_kda_editors WHERE google_sub=?1)",
            [id],
            |r| r.get(0),
        )
        .unwrap_or(false);
    editor || db.query_row("SELECT EXISTS(SELECT 1 FROM axis_match_roles WHERE google_sub=?1 AND role='moderator')",[id],|r|r.get(0)).unwrap_or(false)
}

pub(crate) fn can_submit(db: &Connection, id: &str) -> bool {
    can_moderate(db,id)||db.query_row("SELECT EXISTS(SELECT 1 FROM axis_match_roles WHERE google_sub=?1 AND role='player')",
        [id],|row|row.get(0)).unwrap_or(false)
}

fn allow(methods: &'static str) -> Response {
    let mut response = StatusCode::NO_CONTENT.into_response();
    response
        .headers_mut()
        .insert("allow", HeaderValue::from_static(methods));
    response
}

pub(crate) async fn options_post() -> Response {
    allow("OPTIONS, POST")
}

pub(crate) async fn options_read_write() -> Response {
    allow("GET, HEAD, OPTIONS, POST")
}
