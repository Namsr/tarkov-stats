//! Native helper claim; existing leases, capacity and new assignments are read
//! under one write lock so simultaneous polls never overbook the same helper.
use super::{
    Helper, POLL_MS, Task, authorize, error, open_existing, send, storage, task, unavailable,
};
use crate::{arena, config, now_ms, seasonal_scanner_prep};
use axum::{
    extract::{RawQuery, State},
    http::{HeaderMap, StatusCode},
    response::Response,
};
use rusqlite::{Connection, OpenFlags, TransactionBehavior, params};
use serde_json::{Value, json};
use std::sync::Arc;

const LEASE_MS: i64 = 5 * 60_000;

fn claim(state: &Helper, sub: &str, max: usize) -> rusqlite::Result<Value> {
    let Some(mut db) = open_existing(&state.path, OpenFlags::SQLITE_OPEN_READ_WRITE)? else {
        return Err(rusqlite::Error::InvalidQuery);
    };
    seasonal_scanner_prep::prepare(&mut db, &state.players, &state.cycle, now_ms())
        .map_err(|_| rusqlite::Error::InvalidQuery)?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let now = now_ms();
    let deadline = now + POLL_MS;
    let cycle = &state.cycle;
    tx.execute(
        "INSERT INTO helper_sessions (helper_id,created_at,last_seen_at,polling_until)
         VALUES (?1,?2,?2,?3) ON CONFLICT(helper_id) DO UPDATE SET
         last_seen_at=excluded.last_seen_at,polling_until=excluded.polling_until",
        params![sub, now, deadline],
    )?;
    let mut tasks = live_leases(&tx, cycle, sub, now)?;
    let free = max.saturating_sub(tasks.len());
    if free > 0 {
        // The helper cannot claim operator ban checks or another cycle.
        let mut selected = tx.prepare(
            "SELECT id FROM scan_tasks WHERE mode='seasonal' AND cycle_id=?1
             AND kind IN ('profile','linked_pvp') AND available_at<=?2
             AND (state='queued' OR (state='leased' AND leased_until<=?2))
             ORDER BY priority,available_at,created_at,id LIMIT ?3",
        )?;
        let ids = selected
            .query_map(params![cycle, now, free as i64], |row| row.get::<_, i64>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let mut assign = tx.prepare(
            "UPDATE scan_tasks SET state='leased',lease_owner=?1,leased_until=?2,
             attempts=attempts+1,updated_at=?3 WHERE id=?4
             RETURNING id,cycle_id,aid,kind,priority,previous_profile_updated_at,
             lease_owner,leased_until,attempts,available_at",
        )?;
        for id in ids {
            tasks.push(assign.query_row(params![sub, now + LEASE_MS, now, id], task)?);
        }
    }
    tx.commit()?;
    Ok(json!({"tasks":tasks,"pollingUntil":deadline}))
}

pub(super) fn live_leases(
    db: &Connection,
    cycle: &str,
    sub: &str,
    now: i64,
) -> rusqlite::Result<Vec<Task>> {
    let mut stmt = db.prepare(
        "SELECT id,cycle_id,aid,kind,priority,previous_profile_updated_at,
         lease_owner,leased_until,attempts,available_at FROM scan_tasks WHERE mode='seasonal'
         AND cycle_id=?1 AND lease_owner=?2 AND state='leased' AND leased_until>?3 ORDER BY id",
    )?;
    stmt.query_map(params![cycle, sub, now], task)?.collect()
}

pub(super) async fn respond(
    State(state): State<Arc<Helper>>,
    RawQuery(raw): RawQuery,
    headers: HeaderMap,
) -> Response {
    let now = now_ms();
    let sub = match authorize(&state, &state.claim, &headers, now, 10) {
        Ok(sub) => sub,
        Err(failure) => return failure.response(),
    };
    let args = config::query(raw.as_deref().unwrap_or(""));
    let Some(limit) = arena::number(args.get("limit").map_or("3", String::as_str))
        .filter(|value| (1. ..=3.).contains(value) && value.fract() == 0.)
    else {
        return error(StatusCode::BAD_REQUEST, "Invalid limit");
    };
    let operation = state.clone();
    match storage(&state, move || claim(&operation, &sub, limit as usize)).await {
        Some(body) => send(StatusCode::OK, body),
        None => unavailable(StatusCode::SERVICE_UNAVAILABLE),
    }
}
