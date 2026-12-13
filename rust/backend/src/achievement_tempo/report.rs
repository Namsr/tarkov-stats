use super::{
    Cohort, KEYS, MIN_SAMPLE, Measurement, Model, P1_SAMPLE, Scope, TTL_MS, Unlocks, paths,
    regular_scope, seasonal_scope, summary,
};
use crate::{
    admin_access::{AdminAuth, respond},
    config::Config,
    http,
};
use axum::{
    Router,
    extract::{RawQuery, State},
    http::{HeaderMap, StatusCode},
    response::Response,
    routing::{any, get},
};
use rusqlite::{Connection, OpenFlags, OptionalExtension, params};
use serde::Deserialize;
use serde_json::{Value, json, value::RawValue};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use tokio::sync::Semaphore;

const ROUTE: &str = "/api/admin/achievement-tempo";
const MAX_PUBLICATION: i64 = 64 * 1024 * 1024;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Publication<'a> {
    version: i64,
    scope: Scope,
    exclusions: String,
    generated_at: i64,
    profiles: usize,
    #[serde(borrow)]
    cohorts: &'a RawValue,
}

struct Report {
    auth: AdminAuth,
    source: PathBuf,
    output: PathBuf,
    seasonal: Option<Scope>,
    pending: Arc<Semaphore>,
}

fn evaluate(cohort: &Cohort, measurement: Measurement, aid: i64) -> (Value, Option<f64>) {
    let own = cohort.values.iter().position(|row| row.1 == aid);
    let n = cohort.values.len() - usize::from(own.is_some());
    let q = |p: f64| {
        let rank = ((n as f64 * p).ceil() as usize).saturating_sub(1);
        (n > 0).then(|| cohort.values[rank + usize::from(own.is_some_and(|i| rank >= i))].0)
    };
    let (median, p5, p1) = (q(0.5), q(0.05), (n >= P1_SAMPLE).then(|| q(0.01)).flatten());
    let days = measurement.elapsed.ok();
    let reason = measurement
        .elapsed
        .err()
        .or((n < MIN_SAMPLE).then_some("insufficient_sample"));
    let percentile = days.filter(|_| n >= MIN_SAMPLE).map(|days| {
        let pos = cohort.values.partition_point(|(value, _)| *value <= days);
        (pos - usize::from(own.is_some_and(|i| i < pos))) as f64 / n as f64 * 100.0
    });
    let signal = match (reason, days) {
        (None, Some(days)) if p1.is_some_and(|p| days < p) => "very_fast",
        (None, Some(days)) if p5.is_some_and(|p| days < p) => "fast",
        (None, Some(_)) => "typical",
        _ => "unavailable",
    };
    (
        json!({
            "key":cohort.key,"fromAt":measurement.from_at,"toAt":measurement.to_at,"days":days,
            "reason":reason,"n":n,"median":median,"p5":p5,"p1":p1,"percentile":percentile,"signal":signal
        }),
        percentile,
    )
}

fn open(path: &Path) -> rusqlite::Result<Connection> {
    let db = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    db.busy_timeout(Duration::from_millis(250))?;
    Ok(db)
}

fn read(state: &Report, scope: &Scope, aid: Option<i64>, now: i64) -> super::Result<Value> {
    let mut source = open(&state.source)?;
    let mut output = open(&state.output)?;
    let source = source.transaction()?;
    let output = output.transaction()?;
    let row: Option<Option<String>> = output
        .query_row(
            "SELECT CASE WHEN length(CAST(payload AS BLOB))<=?3 THEN payload ELSE NULL END
         FROM achievement_tempo_publications WHERE mode=?1 AND cycle_id=?2",
            params![scope.mode, scope.cycle_id, MAX_PUBLICATION],
            |row| row.get(0),
        )
        .optional()?;
    let unavailable = |reason| json!({"experimental":true,"affectsPublicRisk":false,"scope":scope,"available":false,"reason":reason});
    let Some(raw) = row else {
        return Ok(unavailable("not_published"));
    };
    let raw = raw.ok_or("tempo publication exceeds read limit")?;
    let published: Publication<'_> = serde_json::from_str(&raw)?;
    if published.version != 2 || published.scope != *scope {
        return Ok(unavailable("not_published"));
    }
    let exclusions = source.query_row(
        "SELECT seed || ':' || revision FROM achievement_tempo_exclusions WHERE id=1",
        [],
        |row| row.get::<_, String>(0),
    )?;
    if published.exclusions != exclusions {
        return Ok(unavailable("exclusions_changed"));
    }
    let age = now.saturating_sub(published.generated_at);
    if !(0..=2 * TTL_MS).contains(&age) {
        return Ok(unavailable("publication_expired"));
    }
    let row: Option<(i64, String)> = if let Some(aid) = aid {
        output
            .query_row(
                "SELECT observed_at, unlocks_json FROM achievement_tempo_profiles
             WHERE mode=?1 AND cycle_id=?2 AND aid=?3",
                params![scope.mode, scope.cycle_id, aid],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?
    } else {
        None
    };
    // These are only read snapshots. Do not retain locks during JSON evaluation.
    source.rollback()?;
    output.rollback()?;
    let cohorts: [Cohort; KEYS.len()] = serde_json::from_str(published.cohorts.get())?;
    if cohorts.iter().zip(KEYS).any(|(cohort, key)| {
        cohort.key != key || !cohort.values.windows(2).all(|pair| pair[0] <= pair[1])
    }) {
        return Err("invalid tempo cohorts".into());
    }
    let mut evaluations = Vec::new();
    let mut strongest: Option<(&str, f64)> = None;
    let observed_at = match (aid, row) {
        (Some(aid), Some((observed_at, unlocks))) => {
            let unlocks: Unlocks = serde_json::from_str(&unlocks)?;
            evaluations.reserve(KEYS.len());
            for (c, measurement) in cohorts
                .iter()
                .zip(Model::default().measurements(&unlocks, scope))
            {
                let (evaluation, percentile) = evaluate(c, measurement, aid);
                if let Some(percentile) = percentile
                    && strongest.is_none_or(|(_, previous)| percentile < previous)
                {
                    strongest = Some((&c.key, percentile));
                }
                evaluations.push(evaluation);
            }
            Some(observed_at)
        }
        _ => None,
    };
    Ok(json!({
        "experimental":true,"affectsPublicRisk":false,"scope":scope,"available":true,
        "generatedAt":published.generated_at,"profiles":published.profiles,"stale":age>TTL_MS,
        "cohorts":cohorts.iter().map(summary).collect::<Vec<_>>(),"aid":aid,"observedAt":observed_at,
        "evaluations":evaluations,"strongest":strongest.map(|(key,_)|key)
    }))
}

async fn get_report(
    State(state): State<Arc<Report>>,
    headers: HeaderMap,
    RawQuery(query): RawQuery,
) -> Response {
    let now = crate::now_ms();
    if let Err(status) = state.auth.require(&headers, now) {
        return respond(status, json!({"error":"admin_access_denied"}));
    }
    let invalid = || respond(StatusCode::BAD_REQUEST, json!({"error":"invalid_request"}));
    let query =
        url::form_urlencoded::parse(query.as_deref().unwrap_or("").as_bytes()).collect::<Vec<_>>();
    let get = |key| {
        query
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, value)| value.as_ref())
    };
    let aid = match get("aid") {
        None => None,
        Some(raw) if raw.len() <= 15 && raw.bytes().all(|ch| ch.is_ascii_digit()) => {
            let Some(id) = raw.parse::<i64>().ok().filter(|id| *id > 0) else {
                return invalid();
            };
            Some(id)
        }
        _ => return invalid(),
    };
    let scope = match get("mode").unwrap_or("regular") {
        "regular" => regular_scope(),
        "seasonal" => {
            let Some(scope) = &state.seasonal else {
                return respond(
                    StatusCode::OK,
                    json!({"available":false,"reason":"season_unavailable"}),
                );
            };
            scope.clone()
        }
        _ => return invalid(),
    };
    let unavailable = || {
        respond(
            StatusCode::SERVICE_UNAVAILABLE,
            json!({"available":false,"reason":"storage_unavailable"}),
        )
    };
    let Ok(permit) = state.pending.clone().try_acquire_owned() else {
        return unavailable();
    };
    let job = tokio::task::spawn_blocking(move || {
        let _admission = permit;
        read(&state, &scope, aid, now).ok()
    });
    match tokio::time::timeout(Duration::from_secs(3), job).await {
        Ok(Ok(Some(value))) => respond(StatusCode::OK, value),
        _ => unavailable(),
    }
}

pub(crate) fn router() -> Router {
    let (source, output) = paths();
    let seasonal = seasonal_scope(&Config::from_env());
    Router::new()
        .route(
            ROUTE,
            get(get_report)
                .options(http::options)
                .fallback(http::method_not_allowed),
        )
        .route("/api/admin/achievement-tempo/", any(http::trailing))
        .with_state(Arc::new(Report {
            auth: AdminAuth::new(),
            source,
            output,
            seasonal,
            pending: Arc::new(Semaphore::new(2)),
        }))
}
