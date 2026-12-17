//! Signed-in favorite enrichment. A private list never enters shared caches.
use super::{Favorite, Favorites, Scope, error, open, read_rows, response};
use crate::{
    arena::Limiter,
    arena_capture, arena_profile_read,
    auth_callback::cookie,
    auth_me::verify,
    config,
    leaderboard::preview::persistent::latest,
    now_ms,
    progression_timeline::stats_json,
    seasonal_capture_drain::Drain,
    snapshot_normalization::Mode,
    tarkov_profile_parser, tarkov_xp_reference,
    tracked_profile_sync::{self, Profile},
    tracked_pve_http::{Source, configured_path},
};
use axum::{
    extract::{RawQuery, State},
    http::{HeaderMap, StatusCode},
    response::Response,
};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};
use std::{
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::sync::{Semaphore, oneshot};

const BUDGET: Duration = Duration::from_secs(10);
struct Levels {
    at: Instant,
    data: Arc<[tarkov_profile_parser::Level]>,
}
pub(super) struct Enrichment {
    source: Option<Source>,
    progression: PathBuf,
    levels: tokio::sync::Mutex<Option<Levels>>,
    rate: Mutex<Limiter>,
    gate: Arc<Semaphore>,
    persist_gate: Arc<Semaphore>,
    drain: Drain,
}
impl Enrichment {
    pub(super) fn new(drain: Drain) -> Self {
        Self {
            source: Source::connect(),
            progression: configured_path(
                &["PROGRESSION_SQLITE_PATH", "PROGRESSION_DB_PATH"],
                "/data/progression.db",
            ),
            levels: tokio::sync::Mutex::default(),
            rate: Mutex::default(),
            gate: Arc::new(Semaphore::new(4)),
            persist_gate: Arc::new(Semaphore::new(8)),
            drain,
        }
    }
    // The existing HTTP budget may drop the receiver while a blocking
    // mutation is running. Keep its ticket inside the blocking job.
    fn persist<T: Send + 'static>(
        &self,
        run: impl FnOnce() -> (T, bool) + Send + 'static,
    ) -> Option<oneshot::Receiver<T>> {
        let permit = self.persist_gate.clone().try_acquire_owned().ok()?;
        self.drain.spawn(move |reply| {
            let (value, confirmed) = run();
            drop(permit);
            let _ = reply.send(value);
            confirmed
        })
    }
    async fn levels(&self, source: &Source) -> Arc<[tarkov_profile_parser::Level]> {
        let mut cached = self.levels.lock().await;
        if let Some(levels) = cached
            .as_ref()
            .filter(|l| l.at.elapsed() < Duration::from_secs(6 * 3600))
        {
            return levels.data.clone();
        }
        let data: Arc<[_]> = tarkov_xp_reference::load_at(&source.client, &source.levels_url())
            .await
            .unwrap_or_else(|_| tarkov_xp_reference::fallback().to_vec())
            .into();
        *cached = Some(Levels {
            at: Instant::now(),
            data: data.clone(),
        });
        data
    }
}
fn stored_mode(db: &Connection, row: &Favorite) -> Option<Value> {
    let (stats,ach)=db.query_row("SELECT CASE WHEN length(CAST(stats_json AS BLOB))<=12582912 THEN stats_json END,
      CASE WHEN achievements IS NULL THEN '[]' WHEN length(CAST(achievements AS BLOB))<=262144 THEN achievements END
      FROM mode_players WHERE mode=?1 AND aid=?2",params![row.mode,row.aid],|r|{
        Ok((r.get::<_,Option<String>>(0)?,r.get::<_,Option<String>>(1)?))
    }).optional().ok().flatten()?;
    serde_json::from_str::<Value>(&ach?).ok()?;
    let decoded = stats_json::decode(&stats?)?;
    decoded.get("nickname")?.as_str()?;
    Some(Value::Object(decoded))
}
fn saved(state: &Favorites, sub: &str) -> Option<(Vec<Favorite>, Vec<Value>)> {
    let db = open(&state.db, false).ok()?;
    let mut list = read_rows(&db, sub, Scope::All).ok()?;
    // The writer owns this account limit; bound reads even on a legacy restore.
    list.truncate(super::LIMIT as usize);
    let rows = list
        .iter()
        .map(|fav| {
            let mut row = json!(fav);
            row["stats"] = Value::Null;
            match fav.mode.as_str() {
                "regular" => {
                    row["stats"] = latest("regular", fav.aid)
                        .ok()
                        .flatten()
                        .unwrap_or(Value::Null)
                }
                "pve" => row["stats"] = stored_mode(&db, fav).unwrap_or(Value::Null),
                "arena" => {
                    let arena = arena_profile_read::read(&db, fav.aid).ok().flatten();
                    if let Some(arena) = arena {
                        row["arena"] = arena;
                    } else {
                        row["arena"] = Value::Null;
                        if let Some(legacy) = stored_mode(&db, fav) {
                            row["stats"] = legacy;
                            row["arenaStatus"] = json!("legacy_incomplete");
                        }
                    }
                }
                _ => {}
            }
            row
        })
        .collect();
    Some((list, rows))
}
fn update_name(state: &Favorites, sub: &str, favorite: &Favorite, name: &str) -> bool {
    if name.is_empty() || favorite.nickname.as_deref() == Some(name) {
        return true;
    }
    open(&state.db, true)
        .and_then(|db| {
            db.execute(
                "UPDATE favorites SET nickname=?1 WHERE user_sub=?2 AND aid=?3 AND mode=?4
            AND cycle_id=?5 AND created_at=?6",
                params![
                    name,
                    sub,
                    favorite.aid,
                    favorite.mode,
                    favorite.cycle_id,
                    favorite.created_at
                ],
            )
        })
        .is_ok()
}
fn save_arena(
    state: &Favorites,
    sub: &str,
    favorite: &Favorite,
    bytes: &[u8],
    expected: i64,
) -> (Option<Value>, bool) {
    let job = arena_capture::Job {
        db: state.db.clone(),
        aid: favorite.aid,
        expected,
        at: now_ms(),
        lease: None,
    };
    let Ok((result, dirty_confirmed)) = arena_capture::store_with_receipt(&job, bytes) else {
        return (None, false);
    };
    if !matches!(result["state"].as_str(), Some("updated" | "unchanged")) {
        return (None, dirty_confirmed);
    }
    let Ok(Some(profile)) =
        open(&state.db, false).and_then(|db| arena_profile_read::read(&db, favorite.aid))
    else {
        return (None, false);
    };
    let confirmed = profile["nickname"]
        .as_str()
        .is_none_or(|name| update_name(state, sub, favorite, name));
    (Some(profile), dirty_confirmed && confirmed)
}
struct Work<'a> {
    state: Arc<Favorites>,
    sub: Arc<str>,
    list: &'a [Favorite],
    pending: &'a [usize],
    data: Mutex<Vec<Value>>,
    next: AtomicUsize,
    force: bool,
}
impl Work<'_> {
    async fn lane(&self, source: &Source) {
        while let Some(&i) = self.pending.get(self.next.fetch_add(1, Ordering::Relaxed)) {
            let item = &self.list[i];
            if item.mode == "arena" {
                self.arena(source, i, item).await;
            } else {
                self.regular(source, i, item).await;
            }
        }
    }
    async fn regular(&self, source: &Source, i: usize, item: &Favorite) {
        let url = source.url_mode(Mode::Regular, item.aid);
        let upstream = if self.force {
            tracked_profile_sync::fetch(&source.client, &url).await
        } else {
            tracked_profile_sync::fetch_cached(&source.client, &url).await
        };
        let raw = match upstream {
            Err(_) => return,
            Ok(Profile::Missing) => {
                self.data.lock().unwrap()[i]["stats"] = Value::Null;
                return;
            }
            Ok(Profile::Found(raw)) => raw,
        };
        let Ok(profile) = serde_json::from_str::<Value>(raw.get()) else {
            return;
        };
        if tarkov_profile_parser::number(&profile["aid"]) != Some(item.aid as f64)
            || !profile["info"].is_object()
        {
            return;
        }
        let Some(service) = self.state.stats.as_ref() else {
            return;
        };
        let levels = service.levels(source).await;
        let Ok(mut parsed) = tarkov_profile_parser::parse(&profile, &levels) else {
            return;
        };
        let stats = parsed["stats"].take();
        let name = stats["nickname"]
            .as_str()
            .filter(|n| !n.is_empty())
            .map(str::to_owned);
        {
            // Publish parsed Regular stats before persistence: an already-started
            // atomic capture may finish after the response budget expires.
            self.data.lock().unwrap()[i]["stats"] = stats;
        }
        let version = tarkov_profile_parser::profile_updated_at(&profile["updated"]);
        let progression = service.progression.clone();
        let state = self.state.clone();
        let sub = self.sub.clone();
        let item = item.clone();
        let Some(task) = service.persist(move || {
            let capture_confirmed = version.is_none_or(|expected| {
                let job = tracked_profile_sync::Job {
                    progression,
                    players: state.db.clone(),
                    mode: Mode::Regular,
                    aid: item.aid,
                    expected,
                };
                tracked_profile_sync::capture_raw_with_dirty(&job, &raw, &levels)
                    .is_ok_and(|(_, dirty)| dirty)
            });
            let name_confirmed = name
                .as_deref()
                .is_none_or(|name| update_name(&state, &sub, &item, name));
            (name, capture_confirmed && name_confirmed)
        }) else {
            return;
        };
        if let Ok(Some(name)) = task.await {
            self.data.lock().unwrap()[i]["nickname"] = json!(name);
        }
    }
    async fn arena(&self, source: &Source, i: usize, item: &Favorite) {
        let url = source.arena_url(item.aid);
        let Ok(Profile::Found(raw)) = tracked_profile_sync::fetch(&source.client, &url).await
        else {
            return;
        };
        let Ok(profile) = serde_json::from_str::<Value>(raw.get()) else {
            return;
        };
        let Some(expected) = tarkov_profile_parser::profile_updated_at(&profile["updated"]) else {
            return;
        };
        let Some(service) = self.state.stats.as_ref() else {
            return;
        };
        let state = self.state.clone();
        let sub = self.sub.clone();
        let favorite = item.clone();
        let Some(task) = service
            .persist(move || save_arena(&state, &sub, &favorite, raw.get().as_bytes(), expected))
        else {
            return;
        };
        let saved = task.await.ok().flatten();
        if let Some(profile) = saved {
            let mut rows = self.data.lock().unwrap();
            let mut row = json!(item);
            if let Some(name) = profile["nickname"].as_str() {
                row["nickname"] = json!(name);
            }
            row["stats"] = Value::Null;
            row["arena"] = profile;
            rows[i] = row;
        }
    }
}
pub(super) async fn respond(
    State(state): State<Arc<Favorites>>,
    RawQuery(raw): RawQuery,
    headers: HeaderMap,
) -> Response {
    let Some(service) = state.stats.as_ref() else {
        return error(StatusCode::NOT_FOUND, "Not found");
    };
    let now = now_ms();
    let ip = headers
        .get(&state.trusted)
        .and_then(|value| value.to_str().ok())
        .map(config::trim)
        .filter(|value| !value.is_empty() && value.len() <= 128)
        .unwrap_or("unknown");
    if !service.rate.lock().unwrap().allow_max(ip, now, 6) {
        return error(StatusCode::TOO_MANY_REQUESTS, "Rate limit exceeded");
    }
    let Some(sub) = state.key.as_ref().and_then(|key| {
        let signed = cookie(&headers, "session")?;
        verify(key, &signed, now / 1000).map(|user| Arc::<str>::from(user.sub))
    }) else {
        return error(StatusCode::UNAUTHORIZED, "Unauthorized");
    };
    let Ok(_permit) = service.gate.clone().try_acquire_owned() else {
        return error(StatusCode::SERVICE_UNAVAILABLE, "Storage unavailable");
    };
    let force = config::query(raw.as_deref().unwrap_or(""))
        .get("refresh")
        .is_some_and(|s| s == "1");
    let store = state.clone();
    let owner = sub.clone();
    let Some((list, rows)) = tokio::task::spawn_blocking(move || saved(&store, &owner))
        .await
        .ok()
        .flatten()
    else {
        return response(StatusCode::OK, json!({"favorites":[]}));
    };
    let indices = list
        .iter()
        .zip(&rows)
        .enumerate()
        .filter_map(|(i, (item, row))| {
            ((item.mode == "regular" && (force || row["stats"].is_null()))
                || (item.mode == "arena" && force))
                .then_some(i)
        })
        .collect::<Vec<_>>();
    if let Some(source) = service.source.as_ref().filter(|_| !indices.is_empty()) {
        let work = Work {
            state: state.clone(),
            sub,
            list: &list,
            pending: &indices,
            data: Mutex::new(rows),
            next: AtomicUsize::new(0),
            force,
        };
        let _ = tokio::time::timeout(BUDGET, async {
            tokio::join!(work.lane(source), work.lane(source));
        })
        .await;
        return response(
            StatusCode::OK,
            json!({"favorites":work.data.into_inner().unwrap()}),
        );
    }
    response(StatusCode::OK, json!({"favorites":rows}))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use tokio::time::timeout;

    #[tokio::test]
    async fn detached_writer_keeps_the_favorites_ticket() {
        let drain = Drain::new();
        let service = Enrichment::new(drain.clone());
        let (admitted, started) = oneshot::channel();
        let (release, paused) = mpsc::channel();
        let reply = service
            .persist(move || {
                admitted.send(()).unwrap();
                ((), paused.recv_timeout(Duration::from_secs(5)).is_ok())
            })
            .unwrap();
        timeout(Duration::from_secs(2), started)
            .await
            .unwrap()
            .unwrap();
        drop(reply);
        drain.close();
        assert!(service.persist(|| ((), true)).is_none());
        assert!(
            timeout(Duration::from_millis(30), drain.wait())
                .await
                .is_err()
        );
        release.send(()).unwrap();
        assert_eq!(
            timeout(Duration::from_secs(2), drain.wait()).await.unwrap(),
            0
        );
    }
}
