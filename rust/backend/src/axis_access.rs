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
