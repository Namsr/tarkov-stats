//! Coalesce reads of the same missing PvE profile across comparison options.
//! Remember only transient failures, never the profile body or a 404.
use crate::tracked_profile_sync::{Profile, ReadError};
use std::{
    collections::{HashMap, VecDeque},
    sync::{Arc, Mutex, Weak},
    time::{Duration, Instant},
};
use tokio::sync::OnceCell;

const RETRY_DELAY: Duration = Duration::from_secs(5);
const MAX_FAILURES: usize = 2048;
type Flight = OnceCell<Result<Arc<Profile>, ReadError>>;

#[derive(Default)]
struct State {
    // At most four admitted source jobs; weak references also allow cancellation.
    pending: HashMap<i64, Weak<Flight>>,
    // Deadlines in completion order; all have the same delay.
    failed: VecDeque<(i64, Instant)>,
}

#[derive(Default)]
pub(super) struct PveReads(Mutex<State>);

impl PveReads {
    pub(super) async fn fetch(
        &self,
        aid: i64,
        read: impl Future<Output = Result<Profile, ReadError>>,
    ) -> Result<Arc<Profile>, &'static str> {
        let flight = {
            let mut state = self.0.lock().unwrap();
            let now = Instant::now();
            while state.failed.front().is_some_and(|(_, until)| *until <= now) {
                state.failed.pop_front();
            }
            if state.failed.iter().any(|(id, _)| *id == aid) {
                return Err("profile_upstream_backoff");
            }
            state.pending.retain(|_, flight| flight.strong_count() > 0);
            if let Some(flight) = state.pending.get(&aid).and_then(Weak::upgrade) {
                flight
            } else {
                let flight = Arc::new(OnceCell::new());
                state.pending.insert(aid, Arc::downgrade(&flight));
                flight
            }
        };
        flight
            .get_or_init(|| async {
                let result = read.await.map(Arc::new);
                // Change flight -> cooldown atomically, before the next reader enters.
                let mut state = self.0.lock().unwrap();
                state.pending.remove(&aid);
                if matches!(result, Err(ReadError::Temporary(_))) {
                    if state.failed.len() >= MAX_FAILURES {
                        state.failed.pop_front();
                    }
                    state.failed.push_back((aid, Instant::now() + RETRY_DELAY));
                }
                result
            })
            .await
            .clone()
            .map_err(|_| "profile_upstream")
    }
}
