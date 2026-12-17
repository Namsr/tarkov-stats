use crate::{arena::Limiter, config, http};
use axum::{
    Router,
    body::Bytes,
    extract::{RawQuery, State},
    http::{HeaderMap, HeaderValue, StatusCode},
    response::{IntoResponse, Response},
    routing::{any, get},
};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    env,
    future::Future,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::sync::{Semaphore, watch};
use url::Url;

const PUBLIC: &str = "public, max-age=300, s-maxage=300";
const MAX_RENDER_URL: usize = 64 * 1024;
const MAX_PROFILE: usize = 4 * 1024 * 1024;
const MAX_IMAGE: usize = 8 * 1024 * 1024;
const STALE: Duration = Duration::from_secs(60 * 60);

#[derive(Clone, Copy, Debug)]
enum Failure {
    Profile(Option<StatusCode>),
    Renderer(u64),
}
type Result = std::result::Result<Bytes, Failure>;
type Pending = watch::Receiver<Option<Result>>;

#[derive(Default)]
struct Entry {
    saved: Option<(Bytes, Instant)>,
    pending: Option<Pending>,
    retry: Option<Instant>,
}

struct Cache {
    entries: Mutex<HashMap<String, Entry>>,
    fresh: Duration,
    image: bool,
}
impl Cache {
    fn new(fresh_minutes: u64, image: bool) -> Self {
        Self {
            entries: Mutex::default(),
            fresh: Duration::from_secs(fresh_minutes * 60),
            image,
        }
    }

    async fn get(
        self: &Arc<Self>,
        key: String,
        load: impl Future<Output = Result> + Send + 'static,
    ) -> std::result::Result<(Bytes, bool), Failure> {
        let now = Instant::now();
        let capped = if self.image {
            Failure::Renderer(1)
        } else {
            Failure::Profile(None)
        };
        let mut pending = {
            let mut entries = self.entries.lock().unwrap();
            let entry = entries.get(&key);
            let fresh = entry
                .and_then(|e| e.saved.as_ref())
                .filter(|(_, when)| now.duration_since(*when) < self.fresh);
            if let Some((bytes, _)) = fresh {
                return Ok((bytes.clone(), false));
            }
            // Only completed images may be served stale, and only for the
            // exact same render URL (including the public loadout).
            let stale = entry
                .and_then(|e| e.saved.as_ref())
                .filter(|(_, when)| self.image && now.duration_since(*when) < STALE)
                .map(|(bytes, _)| bytes.clone());
            if let Some(pending) = entry.and_then(|e| e.pending.as_ref()) {
                if let Some(bytes) = stale {
                    return Ok((bytes, true));
                }
                pending.clone()
            } else {
                if let Some(retry) = entry.and_then(|e| e.retry).filter(|at| *at > now) {
                    return stale.map(|bytes| (bytes, true)).ok_or_else(|| {
                        let left = retry.duration_since(now).as_millis() as u64;
                        Failure::Renderer(left.div_ceil(1000).max(1))
                    });
                }
                prune(&mut entries, 127, 16 * 1024 * 1024);
                if entries.len() >= 128 && !entries.contains_key(&key) {
                    return Err(capped);
                }
                let (send, receive) = watch::channel(None);
                entries.entry(key.clone()).or_default().pending = Some(receive.clone());
                let cache = self.clone();
                tokio::spawn(async move {
                    let result = load.await;
                    let done = Instant::now();
                    let mut entries = cache.entries.lock().unwrap();
                    if let Some(entry) = entries.get_mut(&key) {
                        entry.pending = None;
                        match &result {
                            Ok(bytes)
                                if !cache.image || bytes.len() + key.len() <= 2 * 1024 * 1024 =>
                            {
                                entry.saved = Some((bytes.clone(), done));
                                entry.retry = None;
                            }
                            Ok(_) => {
                                entries.remove(&key);
                            }
                            Err(Failure::Renderer(secs)) => {
                                entry.retry = Some(done + Duration::from_secs(*secs));
                            }
                            Err(_) => {
                                entries.remove(&key);
                            }
                        }
                    }
                    prune(&mut entries, 128, 16 * 1024 * 1024);
                    let _ = send.send(Some(result));
                });
                if let Some(bytes) = stale {
                    return Ok((bytes, true));
                }
                receive
            }
        };
        pending
            .wait_for(Option::is_some)
            .await
            .map_err(|_| capped)?
            .clone()
            .expect("ready result")
            .map(|bytes| (bytes, false))
    }
}
fn prune(entries: &mut HashMap<String, Entry>, max_count: usize, max_bytes: usize) {
    let now = Instant::now();
    entries.retain(|_, entry| {
        entry.pending.is_some()
            || entry
                .saved
                .as_ref()
                .is_some_and(|(_, at)| now.duration_since(*at) < STALE)
            || entry.retry.is_some_and(|at| at > now)
    });
    let weight = |key: &str, entry: &Entry| {
        key.len() + entry.saved.as_ref().map_or(0, |(bytes, _)| bytes.len())
    };
    let mut total: usize = entries.iter().map(|(key, entry)| weight(key, entry)).sum();
    while entries.len() > max_count || total > max_bytes {
        let Some(key) = entries
            .iter()
            .filter(|(_, entry)| entry.pending.is_none())
            .min_by_key(|(_, entry)| entry.saved.as_ref().map(|(_, at)| *at).or(entry.retry))
            .map(|(key, _)| key.clone())
        else {
            break;
        };
        if let Some(entry) = entries.remove(&key) {
            total -= weight(&key, &entry);
        }
    }
}

struct Portrait {
    cfg: config::Config,
    seasonal_template: Option<String>,
    trusted_header: String,
    rate: Mutex<Limiter>,
    client: reqwest::Client,
    fixture: Option<Url>,
    profiles: Arc<Cache>,
    pictures: Arc<Cache>,
    upstream_slots: Semaphore,
}
impl Portrait {
    fn new(cfg: config::Config) -> std::result::Result<Self, Box<dyn std::error::Error>> {
        let fixture = env::var("RUST_PORTRAIT_TEST_ORIGIN")
            .ok()
            .map(|value| {
                let url = Url::parse(&value)?;
                if env::var("RUST_API_BIND").as_deref() != Ok("127.0.0.1:0")
                    || url.scheme() != "http"
                    || url.host_str() != Some("127.0.0.1")
                    || url.port().is_none()
                    || url.path() != "/"
                    || url.query().is_some()
                    || url.fragment().is_some()
                    || !url.username().is_empty()
                    || url.password().is_some()
                {
                    return Err("portrait fixture requires ephemeral loopback".into());
                }
                Ok::<_, Box<dyn std::error::Error>>(url)
            })
            .transpose()?;
        if rustls::crypto::CryptoProvider::get_default().is_none() {
            let _ = rustls::crypto::ring::default_provider().install_default();
        }
        let client = reqwest::Client::builder()
            .https_only(fixture.is_none())
            .user_agent("tarkovstats.ru")
            .redirect(reqwest::redirect::Policy::none())
            .build()?;
        Ok(Self {
            cfg,
            seasonal_template: env::var("SEASONAL_PROFILE_URL_TEMPLATE").ok(),
            trusted_header: config::trusted_ip_header(
                env::var("TRUSTED_IP_HEADER").ok().as_deref(),
            ),
            rate: Mutex::default(),
            client,
            fixture,
            profiles: Arc::new(Cache::new(5, false)),
            pictures: Arc::new(Cache::new(10, true)),
            upstream_slots: Semaphore::new(8),
        })
    }

    fn destination(&self, url: &Url) -> Url {
        if let Some(fixture) = &self.fixture {
            let mut result = fixture.clone();
            result.set_path(url.path());
            result.set_query(url.query());
            result
        } else {
            url.clone()
        }
    }

    async fn profile(&self, upstream: Url, aid: i64) -> Result {
        let failure = Failure::Profile(None);
        let _slot = self.upstream_slots.try_acquire().map_err(|_| failure)?;
        let response = self
            .client
            .get(self.destination(&upstream))
            .timeout(Duration::from_secs(8))
            .header("accept", "application/json")
            .header("accept-encoding", "identity")
            .send()
            .await
            .map_err(|_| failure)?;
        if response.status() == StatusCode::NOT_FOUND {
            return Ok(Bytes::new());
        }
        if !response.status().is_success() {
            return Err(Failure::Profile(Some(response.status())));
        }
        let bytes = body(response, MAX_PROFILE).await.ok_or(failure)?;
        let profile: Value = serde_json::from_slice(&bytes).map_err(|_| failure)?;
        Ok(render_url(&profile, aid).map_or_else(Bytes::new, |url| Bytes::from(url.to_string())))
    }

    async fn image(&self, upstream: Url) -> Result {
        let retry = Failure::Renderer(30);
        let _slot = self
            .upstream_slots
            .try_acquire()
            .map_err(|_| Failure::Renderer(1))?;
        let response = self
            .client
            .get(self.destination(&upstream))
            .timeout(Duration::from_secs(15))
            .header("accept", "application/json")
            .send()
            .await
            .map_err(|_| retry)?;
        let webp = response
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.split(';').next())
            .is_some_and(|v| v.trim().eq_ignore_ascii_case("image/webp"));
        if !response.status().is_success() || !webp {
            return Err(retry);
        }
        body(response, MAX_IMAGE)
            .await
            .filter(|bytes| !bytes.is_empty())
            .ok_or(retry)
    }
}

async fn body(mut response: reqwest::Response, max: usize) -> Option<Bytes> {
    if response
        .content_length()
        .is_some_and(|length| length > max as u64)
    {
        return None;
    }
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.ok()? {
        if body.len().saturating_add(chunk.len()) > max {
            return None;
        }
        body.extend_from_slice(&chunk);
    }
    Some(Bytes::from(body))
}

fn render_url(profile: &Value, aid: i64) -> Option<Url> {
    if profile["aid"].as_f64() != Some(aid as f64) {
        return None;
    }
    let equipment = profile.get("equipment")?;
    if !equipment.get("Items")?.is_array() || !profile["customization"].is_object() {
        return None;
    }
    let customization = &profile["customization"];
    let upper = &customization["upperSuitId"];
    let truthy = match upper {
        Value::Null => false,
        Value::Bool(v) => *v,
        Value::String(v) => !v.is_empty(),
        Value::Number(v) => v.as_f64() != Some(0.0),
        _ => true,
    };
    let defaults = json!({
        "head":"5cc084dd14c02e000b0550a3","body":"5cc0858d14c02e000c6bea66",
        "feet":"5cc085bb14c02e000e67a5c5","hands":"5cc0876314c02e000c6bea6b",
    });
    let customization = if truthy { &defaults } else { customization };
    if !["head", "body", "feet", "hands"].iter().all(|key| {
        customization[*key]
            .as_str()
            .is_some_and(|id| id.len() == 24 && id.bytes().all(|c| c.is_ascii_hexdigit()))
    }) {
        return None;
    }
    let mut url = Url::parse(&format!("https://imagemagic.tarkov.dev/player/{aid}.webp")).ok()?;
    url.query_pairs_mut().append_pair(
        "data",
        &json!({ "aid": aid, "customization": customization, "equipment": equipment }).to_string(),
    );
    Some(url)
}

fn empty(status: StatusCode, cache: &'static str) -> Response {
    (status, [("cache-control", cache)]).into_response()
}
fn unavailable(failure: Failure) -> Response {
    match failure {
        Failure::Profile(status) => {
            let mut response = empty(StatusCode::BAD_GATEWAY, "no-store");
            if let Some(status) = status {
                response
                    .headers_mut()
                    .insert("x-upstream-status", HeaderValue::from(status.as_u16()));
            }
            response
        }
        Failure::Renderer(secs) => {
            let mut response = empty(StatusCode::SERVICE_UNAVAILABLE, "no-store");
            response
                .headers_mut()
                .insert("retry-after", HeaderValue::from(secs));
            response
        }
    }
}
async fn portrait(
    State(state): State<Arc<Portrait>>,
    RawQuery(raw): RawQuery,
    headers: HeaderMap,
) -> Response {
    let query = config::query(raw.as_deref().unwrap_or_default());
    let Some(aid) = query.get("aid").and_then(|input| config::player_id(input)) else {
        return empty(StatusCode::BAD_REQUEST, "no-store");
    };
    let mode = query.get("mode").map(String::as_str);
    let upstream = match mode {
        Some(mode @ ("regular" | "pve" | "arena")) => {
            let path = if mode == "regular" { "profile" } else { mode };
            format!("https://players.tarkov.dev/{path}/{aid}.json")
        }
        Some("seasonal") => {
            let cycle = query.get("cycle").map(String::as_str).unwrap_or_default();
            if !state.cfg.ready(cycle, crate::now_ms()) {
                return empty(StatusCode::NOT_FOUND, "no-store");
            }
            let Some(template) = &state.seasonal_template else {
                return empty(StatusCode::NOT_FOUND, PUBLIC);
            };
            template
                .replace("{mode}", "pvp-season")
                .replace("{aid}", &aid.to_string())
        }
        _ => return empty(StatusCode::BAD_REQUEST, "no-store"),
    };
    let Ok(upstream) = Url::parse(&upstream) else {
        return empty(StatusCode::NOT_FOUND, PUBLIC);
    };
    if upstream.scheme() != "https"
        || upstream.host_str() != Some("players.tarkov.dev")
        || !upstream.username().is_empty()
        || upstream.password().is_some()
    {
        return empty(StatusCode::NOT_FOUND, PUBLIC);
    }
    let ip = headers
        .get(&state.trusted_header)
        .and_then(|v| v.to_str().ok())
        .map(config::trim)
        .filter(|ip| !ip.is_empty() && ip.len() <= 128)
        .unwrap_or("unknown");
    if !state
        .rate
        .lock()
        .unwrap()
        .allow_max(ip, crate::now_ms(), 30)
    {
        return empty(StatusCode::TOO_MANY_REQUESTS, "no-store");
    }
    let loader = Arc::clone(&state);
    let rendered = state
        .profiles
        .get(upstream.to_string(), async move {
            loader.profile(upstream, aid).await
        })
        .await;
    let (rendered, _) = match rendered {
        Ok(value) if !value.0.is_empty() => value,
        Ok(_) => return empty(StatusCode::NOT_FOUND, PUBLIC),
        Err(failure) => return unavailable(failure),
    };
    if rendered.len() > MAX_RENDER_URL {
        return unavailable(Failure::Renderer(1));
    }
    let Some(url) = std::str::from_utf8(&rendered)
        .ok()
        .and_then(|value| Url::parse(value).ok())
    else {
        return unavailable(Failure::Renderer(30));
    };
    let loader = Arc::clone(&state);
    let picture = state
        .pictures
        .get(url.to_string(), async move { loader.image(url).await })
        .await;
    match picture {
        Ok((bytes, stale)) => {
            let mut response = (
                [
                    ("content-type", "image/webp"),
                    ("cache-control", if stale { "no-store" } else { PUBLIC }),
                ],
                bytes,
            )
                .into_response();
            if stale {
                response
                    .headers_mut()
                    .insert("retry-after", HeaderValue::from_static("30"));
            }
            response
        }
        Err(failure) => unavailable(failure),
    }
}
pub fn router(cfg: config::Config) -> std::result::Result<Router, Box<dyn std::error::Error>> {
    Ok(Router::new()
        .route(
            "/api/player/portrait",
            get(portrait)
                .options(http::options)
                .fallback(http::method_not_allowed),
        )
        .route("/api/player/portrait/", any(http::trailing))
        .with_state(Arc::new(Portrait::new(cfg)?)))
}
#[cfg(test)]
mod tests {
    use super::*;
    use tokio::sync::oneshot;

    #[tokio::test]
    async fn stale_image_stays_visible_during_one_refresh_and_when_it_fails() {
        let cache = Arc::new(Cache::new(10, true));
        let key = "complete renderer URL".to_owned();
        let old = Bytes::from_static(b"cached image");
        cache.entries.lock().unwrap().insert(
            key.clone(),
            Entry {
                saved: Some((old.clone(), Instant::now() - Duration::from_secs(601))),
                ..Entry::default()
            },
        );
        let (release, blocker) = oneshot::channel::<()>();
        let first = cache
            .get(key.clone(), async move {
                blocker.await.unwrap();
                Err(Failure::Renderer(30))
            })
            .await
            .unwrap();
        assert_eq!(first, (old.clone(), true));
        let mut pending = cache.entries.lock().unwrap()[&key].pending.clone().unwrap();
        assert_eq!(
            cache
                .get(key.clone(), async { panic!("refresh must coalesce") })
                .await
                .unwrap(),
            (old.clone(), true)
        );
        release.send(()).unwrap();
        pending.wait_for(Option::is_some).await.unwrap();
        assert_eq!(
            cache
                .get(key.clone(), async { panic!("refresh must cool down") })
                .await
                .unwrap(),
            (old, true)
        );

        cache
            .entries
            .lock()
            .unwrap()
            .get_mut(&key)
            .unwrap()
            .saved
            .as_mut()
            .unwrap()
            .1 = Instant::now() - Duration::from_secs(3601);
        assert!(matches!(
            cache
                .get(key, async { panic!("refresh must cool down") })
                .await,
            Err(Failure::Renderer(1..=30))
        ));
    }
}
