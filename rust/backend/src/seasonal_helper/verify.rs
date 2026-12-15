//! Verify a signed helper's stored lease using only the two allowed public
//! upstreams. The browser supplies a task ID, never its account or evidence.
use super::{
    Helper, Task, authorize, error, open_existing, parse_task_id, send, storage, task, unavailable,
};
use crate::{
    config, now_ms, seasonal_capture, seasonal_lifecycle, seasonal_linked, seasonal_manual_capture,
    seasonal_operator, seasonal_scanner_run, seasonal_wire,
    snapshot_normalization::Mode,
    snapshot_upstream, stored_profile_publication, tarkov_profile_parser, tarkov_xp_reference,
    tracked_profile_sync::{self, Profile},
};
use axum::{
    extract::{Request, State},
    http::StatusCode,
    response::Response,
};
use rusqlite::{Connection, OpenFlags, OptionalExtension, TransactionBehavior, params};
use serde_json::{Value, json};
use std::sync::Arc;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
const SLOT_MS: i64 = 15 * 60_000;
const FUTURE_SKEW_MS: i64 = 5 * 60_000;

struct CachedLevels {
    refreshed: std::time::Instant,
    values: Arc<[tarkov_profile_parser::Level]>,
}
#[derive(Default)]
pub(super) struct LevelCache(tokio::sync::Mutex<Option<CachedLevels>>);
impl LevelCache {
    async fn get(
        &self,
        source: &crate::tracked_pve_http::Source,
    ) -> Arc<[tarkov_profile_parser::Level]> {
        let mut cached = self.0.lock().await;
        if let Some(value) = cached
            .as_ref()
            .filter(|value| value.refreshed.elapsed() < std::time::Duration::from_secs(6 * 3600))
        {
            return value.values.clone();
        }
        let values: Arc<[_]> = tarkov_xp_reference::load_at(&source.client, &source.levels_url())
            .await
            .unwrap_or_else(|_| tarkov_xp_reference::fallback().to_vec())
            .into();
        *cached = Some(CachedLevels {
            refreshed: std::time::Instant::now(),
            values: values.clone(),
        });
        values
    }
}

#[derive(Debug)]
struct LeaseLost;
impl std::fmt::Display for LeaseLost {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("helper lease changed")
    }
}
impl std::error::Error for LeaseLost {}

fn lookup(
    db: &Connection,
    cycle: &str,
    sub: &str,
    id: i64,
    at: i64,
) -> rusqlite::Result<Option<Task>> {
    db.query_row("SELECT id,cycle_id,aid,kind,priority,previous_profile_updated_at,
        lease_owner,leased_until,attempts,available_at FROM scan_tasks WHERE id=?1
        AND mode='seasonal' AND cycle_id=?2 AND lease_owner=?3 AND state='leased' AND leased_until>?4
        AND kind IN ('profile','linked_pvp')",params![id,cycle,sub,at],task).optional()
}

fn fence(db: &Connection, selected: &Task, now: i64) -> Result<()> {
    let lease = lookup(
        db,
        &selected.cycle_id,
        &selected.lease_owner,
        selected.id,
        now,
    )?;
    if lease.is_some_and(|row| {
        row.aid == selected.aid
            && row.kind == selected.kind
            && row.attempts == selected.attempts
            && row.leased_until == selected.leased_until
            && row.previous_profile_updated_at == selected.previous_profile_updated_at
    }) {
        Ok(())
    } else {
        Err(LeaseLost.into())
    }
}

fn finish(db: &Connection, selected: &Task) -> Result<()> {
    let now = now_ms();
    fence(db, selected, now)?;
    db.execute(
        "UPDATE scan_tasks SET state='completed',lease_owner=NULL,leased_until=NULL,
        updated_at=?1 WHERE id=?2",
        params![now, selected.id],
    )?;
    seasonal_scanner_run::followup_locked(db, &selected.cycle_id, selected.id, now)?;
    Ok(())
}

fn write_seasonal(
    state: &Helper,
    selected: &Task,
    payload: &Value,
    options: &seasonal_wire::Options,
) -> Result<Value> {
    let at = now_ms();
    let hours = seasonal_lifecycle::trusted(&state.players, selected.aid)
        .ok()
        .flatten();
    seasonal_capture::store(
        &state.path,
        payload,
        options,
        selected.aid,
        1,
        at,
        Some(seasonal_capture::Lifecycle {
            hours,
            fence: Some(&|db| fence(db, selected, now_ms())),
            finish: Some(&|db| finish(db, selected)),
        }),
    )
}

fn write_linked(
    state: &Helper,
    selected: &Task,
    snapshot: &crate::snapshot_capture::Input,
    at: i64,
) -> Result<()> {
    let Some(mut db) = open_existing(&state.path, OpenFlags::SQLITE_OPEN_READ_WRITE)? else {
        return Err(rusqlite::Error::InvalidQuery.into());
    };
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    fence(&tx, selected, now_ms())?;
    // The Regular owned projection is in a separate SQLite file. The
    // versioned upsert can safely repeat if the Seasonal commit fails later.
    let public = stored_profile_publication::write(&state.players, Mode::Regular, snapshot, at)?;
    if public.state == "excluded" {
        return Err(LeaseLost.into());
    }
    let hours = snapshot.stats["hoursPlayed"]
        .as_f64()
        .ok_or("missing PvP hours")?;
    seasonal_linked::record_locked(
        &tx,
        &selected.cycle_id,
        selected.aid,
        seasonal_linked::Linked {
            hours,
            achievement_ids: snapshot.achievement_ids.clone(),
            version: Some(snapshot.upstream_updated_at),
        },
        at,
    )?;
    finish(&tx, selected)?;
    tx.commit()?;
    Ok(())
}

fn conflict(message: &'static str) -> Response {
    error(StatusCode::CONFLICT, message)
}
fn dependency(message: &'static str) -> Response {
    error(StatusCode::BAD_GATEWAY, message)
}
fn invalid_lease() -> Response {
    conflict("Invalid lease")
}
fn failed() -> Response {
    unavailable(StatusCode::SERVICE_UNAVAILABLE)
}

async fn capture_seasonal(state: Arc<Helper>, selected: Task) -> Response {
    let Some(source) = state.verify_source.as_ref() else {
        return failed();
    };
    let cfg = config::Config::from_env();
    let Some(options) = seasonal_manual_capture::options(&selected.cycle_id, &cfg) else {
        return failed();
    };
    let Some(endpoint) = state
        .template
        .as_ref()
        .and_then(|template| seasonal_operator::endpoint(template, selected.aid))
    else {
        return failed();
    };
    let Ok(mut url) = url::Url::parse(&source.seasonal_profile_url(endpoint)) else {
        return failed();
    };
    let at = now_ms();
    url.query_pairs_mut()
        .append_pair("v", &(at / SLOT_MS).to_string());
    let payload = match tracked_profile_sync::body(
        source
            .client
            .get(url)
            .header("accept", "application/json")
            .send()
            .await,
    )
    .await
    {
        Ok(Profile::Found(raw)) => serde_json::from_str::<Value>(raw.get()).ok(),
        _ => None,
    };
    let Some(payload) = payload else {
        return dependency("Profile unavailable");
    };
    let Ok(parsed) = seasonal_wire::parse(&payload, &options) else {
        return conflict("Invalid upstream profile");
    };
    let profile = &parsed["profile"];
    if profile["aid"] != selected.aid {
        return conflict("identity_mismatch");
    }
    let Some(version) = profile["profileUpdatedAt"].as_i64() else {
        return conflict("invalid_timestamp");
    };
    if version > now_ms().saturating_add(FUTURE_SKEW_MS) {
        return conflict("invalid_timestamp");
    }
    if selected
        .previous_profile_updated_at
        .is_some_and(|at| version <= at)
    {
        return conflict("stale_profile");
    }
    if selected.leased_until <= now_ms() {
        return conflict("lease_expired");
    }
    let owned = state.clone();
    match storage(&state, move || {
        Ok(
            match write_seasonal(&owned, &selected, &payload, &options) {
                Ok(loaded) if loaded["ok"] == true => Some(Ok(loaded["capture"]["status"].clone())),
                Err(error) if error.is::<LeaseLost>() => Some(Err(())),
                _ => None,
            },
        )
    })
    .await
    {
        Some(Some(Ok(status))) => send(StatusCode::OK, json!({"completed":true,"capture":status})),
        Some(Some(Err(()))) => invalid_lease(),
        _ => failed(),
    }
}

async fn capture_linked(state: Arc<Helper>, selected: Task) -> Response {
    let Some(source) = state.verify_source.as_ref() else {
        return failed();
    };
    let url = source.url_mode(Mode::Regular, selected.aid);
    let raw = match tracked_profile_sync::fetch(&source.client, &url).await {
        Ok(Profile::Missing) => return conflict("PvP profile is not cached yet"),
        Ok(Profile::Found(raw)) => raw,
        Err(_) => return dependency("PvP profile unavailable"),
    };
    let aid = serde_json::from_str::<Value>(raw.get())
        .ok()
        .and_then(|doc| tarkov_profile_parser::number(&doc["aid"]));
    if aid != Some(selected.aid as f64) {
        return conflict("PvP profile account mismatch");
    }
    let levels = state.verify_levels.get(source).await;
    let at = now_ms();
    let packet = format!(r#"{{"profile":{},"capturedAt":{at}}}"#, raw.get());
    let Ok(snapshot_upstream::Prepared::Snapshot(snapshot)) =
        snapshot_upstream::prepare_with_levels(
            packet.as_bytes(),
            selected.aid,
            Mode::Regular,
            1,
            &levels,
        )
    else {
        return dependency("PvP profile unavailable");
    };
    let owned = state.clone();
    match storage(&state, move || {
        Ok(match write_linked(&owned, &selected, &snapshot, at) {
            Ok(()) => Some(true),
            Err(error) if error.is::<LeaseLost>() => Some(false),
            Err(_) => None,
        })
    })
    .await
    {
        Some(Some(true)) => send(
            StatusCode::OK,
            json!({"completed":true,"kind":"linked_pvp"}),
        ),
        Some(Some(false)) => invalid_lease(),
        _ => failed(),
    }
}

pub(super) async fn respond(State(state): State<Arc<Helper>>, req: Request) -> Response {
    let at = now_ms();
    let sub = match authorize(&state, &state.verify, req.headers(), at, 40) {
        Ok(sub) => sub,
        Err(err) => return err.response(),
    };
    let Some(id) = parse_task_id(req).await else {
        return error(StatusCode::BAD_REQUEST, "Invalid request");
    };
    let Ok(_permit) = state.verify_network.clone().try_acquire_owned() else {
        return failed();
    };
    let owned = state.clone();
    let selected = match storage(&state, move || {
        let Some(db) = open_existing(&owned.path, OpenFlags::SQLITE_OPEN_READ_ONLY)? else {
            return Ok(None);
        };
        lookup(&db, &owned.cycle, &sub, id, now_ms())
    })
    .await
    {
        Some(Some(task)) => task,
        Some(None) => return invalid_lease(),
        None => return failed(),
    };
    match selected.kind.as_str() {
        "profile" => capture_seasonal(state, selected).await,
        "linked_pvp" => capture_linked(state, selected).await,
        _ => invalid_lease(),
    }
}
