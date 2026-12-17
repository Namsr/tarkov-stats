//! Tracks already admitted public profile capture work, not global web I/O.
use tokio::sync::{oneshot, watch};

#[derive(Clone, Copy, Default)]
struct State {
    closing: bool,
    active: usize,
    incomplete: u64,
}

#[derive(Clone)]
pub(crate) struct Drain(watch::Sender<State>);

pub(crate) struct Ticket {
    drain: Drain,
    complete: bool,
}

impl Ticket {
    pub(crate) fn complete(mut self, complete: bool) {
        self.complete = complete;
    }
}

impl Drop for Ticket {
    fn drop(&mut self) {
        self.drain.0.send_modify(|state| {
            state.active -= 1;
            if !self.complete {
                state.incomplete = state.incomplete.saturating_add(1);
            }
        });
    }
}

impl Drain {
    pub(crate) fn new() -> Self {
        Self(watch::channel(State::default()).0)
    }

    pub(crate) fn admit(&self) -> Option<Ticket> {
        let mut admitted = false;
        self.0.send_if_modified(|state| {
            if state.closing {
                return false;
            }
            state.active += 1;
            admitted = true;
            true
        });
        admitted.then(|| Ticket {
            drain: self.clone(),
            complete: false,
        })
    }

    /// Retain admission until all blocking work (including work after sending
    /// the HTTP reply) has ended. The receiver does not own the write ticket.
    pub(crate) fn spawn<T: Send + 'static>(
        &self,
        run: impl FnOnce(oneshot::Sender<T>) -> bool + Send + 'static,
    ) -> Option<oneshot::Receiver<T>> {
        let ticket = self.admit()?;
        let (send, reply) = oneshot::channel();
        tokio::task::spawn_blocking(move || {
            ticket.complete(run(send));
        });
        Some(reply)
    }

    pub(crate) fn close(&self) {
        self.0.send_modify(|state| state.closing = true);
    }

    /// Returns the number of unfinished or unconfirmed follow-ups, including unwind.
    /// Call only after closing admission; zero active is not a backup fence.
    pub(crate) async fn wait(&self) -> u64 {
        let mut rx = self.0.subscribe();
        let done = rx
            .wait_for(|state| state.closing && state.active == 0)
            .await
            .expect("the drain retains its sender");
        done.incomplete
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{sync::mpsc, time::Duration};
    use tokio::time::timeout;

    const TEST_LIMIT: Duration = Duration::from_secs(2);

    #[tokio::test]
    async fn response_does_not_release_a_running_postcommit_operation() {
        let drain = Drain::new();
        let (resume, paused) = mpsc::channel();
        let reply = drain
            .spawn(move |send| {
                let _ = send.send("response");
                paused.recv_timeout(TEST_LIMIT).is_ok()
            })
            .unwrap();
        assert_eq!(
            timeout(TEST_LIMIT, reply).await.unwrap().unwrap(),
            "response"
        );
        drain.close();
        assert!(drain.spawn(|_: oneshot::Sender<()>| true).is_none());
        assert!(
            timeout(Duration::from_millis(20), drain.wait())
                .await
                .is_err()
        );
        resume.send(()).unwrap();
        assert_eq!(timeout(TEST_LIMIT, drain.wait()).await.unwrap(), 0);
    }

    #[tokio::test]
    async fn abandoned_response_does_not_cancel_tracked_work() {
        let drain = Drain::new();
        let (resume, paused) = mpsc::channel();
        let (completed, done) = oneshot::channel();
        let reply = drain
            .spawn(move |send| {
                paused.recv_timeout(TEST_LIMIT).unwrap();
                assert!(send.send(()).is_err());
                let _ = completed.send(());
                true
            })
            .unwrap();
        drop(reply);
        drain.close();
        resume.send(()).unwrap();
        timeout(TEST_LIMIT, done).await.unwrap().unwrap();
        assert_eq!(timeout(TEST_LIMIT, drain.wait()).await.unwrap(), 0);
    }

    #[tokio::test]
    async fn failed_and_panicking_work_release_but_do_not_certify_success() {
        let drain = Drain::new();
        let failure = drain
            .spawn(|s| {
                let _ = s.send(());
                false
            })
            .unwrap();
        let panic = drain
            .spawn(|_: oneshot::Sender<()>| panic!("fixture"))
            .unwrap();
        drain.close();
        timeout(TEST_LIMIT, failure).await.unwrap().unwrap();
        assert!(timeout(TEST_LIMIT, panic).await.unwrap().is_err());
        assert_eq!(timeout(TEST_LIMIT, drain.wait()).await.unwrap(), 2);
    }
}
