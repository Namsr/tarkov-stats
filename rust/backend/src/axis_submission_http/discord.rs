use super::{
    Reply, Submit, deny, invalid, mismatch, read_bounded, recognize, response, unavailable,
};
use crate::{
    axis_ocr_context::{self, UploadRoster},
    axis_review_names,
    axis_submission_write::{self, Outcome},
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
use ring::hmac;
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    env,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::sync::Semaphore;

struct Config {
    key: hmac::Key,
    tag: hmac::Tag,
    guild: String,
    channels: HashSet<String>,
}
struct Body {
    number: i64,
    guild: String,
    channel: String,
    parent: Option<String>,
    author: String,
    image: String,
    capture_only: bool,
}
#[derive(Default)]
struct Buckets {
    guild: [VecDeque<Instant>; 2],
    author: HashMap<(bool, String), VecDeque<Instant>>,
}
struct StateData {
    inner: Arc<Submit>,
    config: Option<Config>,
    capture: Arc<Semaphore>,
    ingress: Arc<Semaphore>,
    limits: Mutex<Buckets>,
}
fn snowflake(value: &str) -> bool {
    (17..=20).contains(&value.len()) && value.bytes().all(|c| c.is_ascii_digit())
}
fn build_config() -> Option<Config> {
    let secret = env::var("AXIS_DISCORD_SECRET")
        .ok()
        .filter(|s| s.encode_utf16().count() >= 32)?;
    let guild = env::var("AXIS_DISCORD_GUILD_ID")
        .ok()
        .map(|s| trim(&s).into())
        .filter(|s: &String| snowflake(s))?;
    let channels = env::var("AXIS_DISCORD_CHANNEL_IDS")
        .ok()?
        .split(',')
        .map(trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect::<HashSet<_>>();
    if channels.is_empty() || channels.iter().any(|id| !snowflake(id)) {
        return None;
    }
    // HMAC here is only a constant-time comparable, fixed-size fingerprint of
    // the configured secret. The original secret is not kept or logged.
    let key = hmac::Key::new(hmac::HMAC_SHA256, b"tarkovstats/axis-discord-bearer");
    let tag = hmac::sign(&key, secret.as_bytes());
    Some(Config {
        key,
        tag,
        guild,
        channels,
    })
}
fn bearer(config: &Config, value: &str) -> bool {
    let Some(offset) = value.find(char::is_whitespace) else {
        return false;
    };
    let (scheme, right) = value.split_at(offset);
    let supplied = right.trim_start_matches(char::is_whitespace);
    scheme.eq_ignore_ascii_case("bearer")
        && !supplied.is_empty()
        && !supplied.chars().any(char::is_whitespace)
        && hmac::verify(&config.key, supplied.as_bytes(), config.tag.as_ref()).is_ok()
}
fn parse(raw: &[u8]) -> Option<Body> {
    let raw: Value =
        serde_json::from_slice(raw.strip_prefix(b"\xef\xbb\xbf").unwrap_or(raw)).ok()?;
    let number = raw
        .get("matchNumber")?
        .as_f64()
        .filter(|n| n.fract() == 0. && (1.0..=9_007_199_254_740_991.0).contains(n))?;
    let required = |key| {
        raw.get(key)?
            .as_str()
            .filter(|s| snowflake(s))
            .map(str::to_owned)
    };
    let parent = if raw.get("parentChannelId")?.is_null() {
        None
    } else {
        Some(required("parentChannelId")?)
    };
    required("messageId")?;
    required("attachmentId")?;
    let capture_only = match raw.get("captureOnly") {
        Some(p) => p.as_bool()?,
        None => false,
    };
    Some(Body {
        number: number as i64,
        guild: required("guildId")?,
        channel: required("channelId")?,
        parent,
        author: required("authorId")?,
        image: raw
            .get("photo")?
            .get("data")?
            .as_str()
            .filter(|s| !s.is_empty())?
            .into(),
        capture_only,
    })
}
fn update(queue: &mut VecDeque<Instant>, now: Instant, limit: usize) -> bool {
    while queue
        .front()
        .is_some_and(|earliest| now.saturating_duration_since(*earliest) >= Duration::from_secs(60))
    {
        queue.pop_front();
    }
    if queue.len() >= limit {
        return false;
    }
    queue.push_back(now);
    true
}
impl Buckets {
    fn allow(&mut self, body: &Body) -> bool {
        let now = Instant::now();
        if !update(&mut self.guild[usize::from(body.capture_only)], now, 30) {
            return false;
        }
        self.author.retain(|_, q| {
            q.back()
                .is_some_and(|last| now.saturating_duration_since(*last) < Duration::from_secs(60))
        });
        update(
            self.author
                .entry((body.capture_only, body.author.clone()))
                .or_default(),
            now,
            6,
        )
    }
}
fn photo_score(result: &Value) -> Option<i64> {
    let read = |value: &Value, certainty: &Value| {
        value.as_i64().filter(|n| (0..=9999).contains(n))?;
        certainty
            .as_f64()
            .filter(|v| v.is_finite() && (0.0..=1.0).contains(v))
    };
    let mut lowest = read(&result["score"]["left"], &result["scoreConfidence"]["left"])?.min(read(
        &result["score"]["right"],
        &result["scoreConfidence"]["right"],
    )?);
    for row in result["rows"].as_array()? {
        for stat in ["kills", "deaths", "assists"] {
            lowest = lowest.min(read(&row[stat], &row["numberConfidence"][stat])?);
        }
    }
    Some(((lowest * 100.).floor() as i64).min(99))
}
fn unique_names(values: impl Iterator<Item = String>) -> Vec<String> {
    let mut seen = HashSet::new();
    values
        .filter(|s| !s.is_empty() && seen.insert(s.clone()))
        .collect()
}
fn reply_summary(
    number: i64,
    stored: &Value,
    review: &Value,
    result: &Value,
    evidence: &Value,
    revision: &str,
    total: usize,
) -> Reply {
    let count = stored["players"].as_array().map_or(0, Vec::len);
    let percent = if total == 0 {
        0
    } else {
        (count as f64 / total as f64 * 100.).round() as i64
    };
    let non_empty = |v: &Value| v.as_array().is_some_and(|rows| !rows.is_empty());
    let needs_review = !review.is_null()
        && (non_empty(&review["missingStats"])
            || non_empty(&review["nicknameMismatches"])
            || review["unreadableNames"].as_i64().is_some_and(|n| n > 0)
            || non_empty(&review["conflicts"])
            || !review["roundConflict"].is_null()
            || stored["rounds"].is_null());
    let photo_conflicts = review["submissions"]
        .as_array()
        .and_then(|entries| {
            entries
                .iter()
                .find(|receipt| receipt["photoRevision"].as_str() == Some(revision))
        })
        .and_then(|row| row["conflicts"].as_array())
        .or_else(|| stored["conflicts"].as_array());
    let conflict_players = unique_names(
        photo_conflicts
            .into_iter()
            .flatten()
            .filter_map(|s| s["name"].as_str())
            .map(str::to_owned),
    );
    let missing = stored["missingPlayers"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|p| p["name"].as_str())
        .collect::<Vec<_>>();
    let unmatched = unique_names(
        evidence["unmatchedNames"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(|s| trim(s).to_owned()),
    );
    (
        StatusCode::OK,
        json!({"ok":true,"matchNumber":number,
        "recognizedPlayers":count,"totalPlayers":total,"coveragePercent":percent,"confidencePercent":photo_score(result),
        "needsReview":needs_review,"missingPlayers":missing,"unmatchedNames":unmatched,"conflictPlayers":conflict_players}),
    )
}
fn process(state: &Submit, body: Body) -> Reply {
    let actor = format!("discord_{}", body.author);
    let Some(runtime) = &state.env else {
        return unavailable();
    };
    if body.capture_only {
        let value = axis_submission_write::capture_service(
            &state.archive,
            &runtime.vips,
            body.number,
            actor,
            body.image,
            crate::now_ms(),
        );
        return match value["error"].as_str() {
            None => (StatusCode::OK, value),
            Some("not_scoreboard") => deny(StatusCode::UNPROCESSABLE_ENTITY, "not_scoreboard"),
            Some("match_not_found") => deny(StatusCode::NOT_FOUND, "match_not_found"),
            Some("photo_too_large") => deny(StatusCode::PAYLOAD_TOO_LARGE, "photo_too_large"),
            Some("invalid_submission") => invalid(),
            Some("submission_conflict") => deny(StatusCode::CONFLICT, "submission_conflict"),
            _ => unavailable(),
        };
    }
    let participants =
        match axis_ocr_context::for_upload(&state.archive, &state.players, body.number) {
            Ok(UploadRoster::Found(people)) => people,
            Ok(UploadRoster::Missing) => return deny(StatusCode::NOT_FOUND, "match_not_found"),
            Ok(UploadRoster::Unsupported) => return mismatch(),
            Err(_) => return unavailable(),
        };
    let (photo, result) = match recognize(state, &body.image) {
        Ok(v) => v,
        Err(reply) => return reply,
    };
    let revision = photo.revision.clone();
    let Ok(result) = serde_json::to_value(result) else {
        return unavailable();
    };
    let Ok(proposed) = axis_review_names::upload_evidence(&result, &participants) else {
        return mismatch();
    };
    let Ok(work) =
        axis_submission_write::from_server(body.number, photo, &participants, &result, actor, None)
    else {
        return mismatch();
    };
    match axis_submission_write::submit(&state.archive, work, crate::now_ms(), true, false) {
        Ok(Outcome::Saved(value)) => {
            let review =
                match axis_ocr_context::uploaded_review(&state.archive, body.number, &participants)
                {
                    Ok(value) => value.unwrap_or(Value::Null),
                    Err(_) => return unavailable(),
                };
            reply_summary(
                body.number,
                &value,
                &review,
                &result,
                &proposed["evidence"],
                &revision,
                participants.as_array().map_or(0, Vec::len),
            )
        }
        Ok(Outcome::Missing) => deny(StatusCode::NOT_FOUND, "match_not_found"),
        Ok(Outcome::Stale) => deny(StatusCode::CONFLICT, "submission_conflict"),
        _ => unavailable(),
    }
}
async fn route(State(state): State<Arc<StateData>>, request: Request) -> Response {
    let Some(config) = &state.config else {
        return response(deny(
            StatusCode::SERVICE_UNAVAILABLE,
            "discord_integration_disabled",
        ));
    };
    if !request
        .headers()
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| bearer(config, v))
    {
        return response(deny(StatusCode::UNAUTHORIZED, "Unauthorized"));
    }
    if !super::is_json(request.headers()) {
        return response(deny(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "Content-Type must be application/json",
        ));
    }
    let Ok(input_slot) = state.ingress.clone().try_acquire_owned() else {
        return response(unavailable());
    };
    let bytes = match read_bounded(request).await {
        Ok(bytes) => bytes,
        Err(reply) => return response(reply),
    };
    let Some(body) = parse(&bytes) else {
        return response(invalid());
    };
    drop(bytes);
    drop(input_slot);
    if config.guild != body.guild
        || !config.channels.contains(&body.channel)
            && !body
                .parent
                .as_ref()
                .is_some_and(|parent| config.channels.contains(parent))
    {
        return response(deny(StatusCode::FORBIDDEN, "Forbidden"));
    }
    if !state
        .limits
        .lock()
        .is_ok_and(|mut buckets| buckets.allow(&body))
    {
        return response(deny(StatusCode::TOO_MANY_REQUESTS, "rate_limited"));
    }
    let pending = if body.capture_only {
        state.capture.clone()
    } else {
        state.inner.pending.clone()
    };
    let Ok(permit) = pending.try_acquire_owned() else {
        return response(unavailable());
    };
    let finished = tokio::task::spawn_blocking(move || {
        let _admission = permit;
        process(&state.inner, body)
    })
    .await;
    response(finished.unwrap_or_else(|_| unavailable()))
}
pub(super) fn router(inner: Arc<Submit>) -> Router {
    Router::new()
        .route(
            "/api/integrations/discord/axis-submission",
            post(route)
                .options(crate::axis_access::options_post)
                .fallback(http::method_not_allowed),
        )
        .route(
            "/api/integrations/discord/axis-submission/",
            any(http::trailing),
        )
        .with_state(Arc::new(StateData {
            inner,
            config: build_config(),
            capture: Arc::new(Semaphore::new(4)),
            ingress: Arc::new(Semaphore::new(6)),
            limits: Mutex::default(),
        }))
}
