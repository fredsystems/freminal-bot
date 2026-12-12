//! What the bot has been doing, for the status board and `/healthz`.

use std::{
    sync::{Mutex, MutexGuard, PoisonError},
    time::Duration,
};

use jiff::Timestamp;
use tokio::sync::mpsc;

/// How long the Discord connection may be down before `/healthz` fails.
pub const DISCONNECTED_GRACE: Duration = Duration::from_secs(5 * 60);
/// Notes beyond this many in flight are dropped rather than queued forever.
const NOTE_BACKLOG: usize = 64;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Outcome {
    pub at: Timestamp,
    /// `Ok` carries a short summary, `Err` the error.
    pub result: Result<String, String>,
}

/// A point-in-time copy of the bot's state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Snapshot {
    pub started: Timestamp,
    pub version: &'static str,
    pub connected: bool,
    /// When the connection state last changed.
    pub connection_since: Timestamp,
    pub latency: Option<Duration>,
    pub last_reconcile: Option<Outcome>,
    pub last_webhook: Option<(Timestamp, String)>,
    pub webhooks: u64,
    pub jobs_ok: u64,
    pub jobs_failed: u64,
    pub last_error: Option<(Timestamp, String)>,
}

#[derive(Debug)]
pub struct Health {
    state: Mutex<Snapshot>,
    notes: mpsc::Sender<String>,
}

impl Health {
    /// Returns the shared state and the receiving end of the note queue,
    /// which the status board drains.
    #[must_use]
    pub fn new(now: Timestamp) -> (Self, mpsc::Receiver<String>) {
        let (notes, rx) = mpsc::channel(NOTE_BACKLOG);
        let health = Self {
            state: Mutex::new(Snapshot {
                started: now,
                version: env!("CARGO_PKG_VERSION"),
                connected: false,
                connection_since: now,
                latency: None,
                last_reconcile: None,
                last_webhook: None,
                webhooks: 0,
                jobs_ok: 0,
                jobs_failed: 0,
                last_error: None,
            }),
            notes,
        };
        (health, rx)
    }

    fn lock(&self) -> MutexGuard<'_, Snapshot> {
        // The state is plain counters and timestamps; a panic mid-update
        // cannot leave it inconsistent in any way that matters.
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    #[must_use]
    pub fn snapshot(&self) -> Snapshot {
        self.lock().clone()
    }

    /// Queues a line for the status channel. Never blocks; a full queue drops
    /// the note.
    pub fn note(&self, text: impl Into<String>) {
        let _ = self.notes.try_send(text.into());
    }

    /// Records the Discord connection state. Returns `true` when it changed.
    pub fn set_connection(
        &self,
        connected: bool,
        latency: Option<Duration>,
        now: Timestamp,
    ) -> bool {
        let mut state = self.lock();
        state.latency = latency;
        if state.connected == connected {
            return false;
        }
        state.connected = connected;
        state.connection_since = now;
        true
    }

    pub fn record_webhook(&self, event: &str, now: Timestamp) {
        let mut state = self.lock();
        state.webhooks += 1;
        state.last_webhook = Some((now, event.to_owned()));
    }

    pub fn record_job(&self, result: Result<(), String>, now: Timestamp) {
        let mut state = self.lock();
        match result {
            Ok(()) => state.jobs_ok += 1,
            Err(error) => {
                state.jobs_failed += 1;
                state.last_error = Some((now, error));
            }
        }
    }

    pub fn record_reconcile(&self, result: Result<String, String>, now: Timestamp) {
        self.lock().last_reconcile = Some(Outcome { at: now, result });
    }

    /// Healthy while connected, while disconnected for less than the grace
    /// period, and during startup.
    #[must_use]
    pub fn is_healthy(&self, now: Timestamp) -> bool {
        let state = self.lock();
        let grace = jiff::SignedDuration::try_from(DISCONNECTED_GRACE).unwrap_or_default();
        state.connected
            || now.duration_since(state.connection_since) < grace
            || now.duration_since(state.started) < grace
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(secs: i64) -> Timestamp {
        Timestamp::from_second(secs).unwrap()
    }

    #[test]
    fn connection_changes_are_reported_once() {
        let (health, _rx) = Health::new(at(0));
        assert!(health.set_connection(true, Some(Duration::from_millis(40)), at(1)));
        assert!(!health.set_connection(true, Some(Duration::from_millis(50)), at(2)));
        let snap = health.snapshot();
        assert!(snap.connected);
        assert_eq!(snap.connection_since, at(1));
        assert_eq!(snap.latency, Some(Duration::from_millis(50)));
    }

    #[test]
    fn health_allows_startup_and_short_outages() {
        let (health, _rx) = Health::new(at(0));
        assert!(health.is_healthy(at(60)), "starting up");
        assert!(!health.is_healthy(at(600)), "never connected");
        health.set_connection(true, None, at(10));
        assert!(health.is_healthy(at(10_000)));
        health.set_connection(false, None, at(10_000));
        assert!(health.is_healthy(at(10_100)), "brief outage");
        assert!(!health.is_healthy(at(10_400)), "long outage");
    }

    #[test]
    fn counters_and_outcomes() {
        let (health, _rx) = Health::new(at(0));
        health.record_webhook("issues", at(5));
        health.record_webhook("release", at(6));
        health.record_job(Ok(()), at(7));
        health.record_job(Err("boom".into()), at(8));
        health.record_reconcile(Ok("9 issues".into()), at(9));
        let snap = health.snapshot();
        assert_eq!(snap.webhooks, 2);
        assert_eq!(snap.last_webhook, Some((at(6), "release".into())));
        assert_eq!((snap.jobs_ok, snap.jobs_failed), (1, 1));
        assert_eq!(snap.last_error, Some((at(8), "boom".into())));
        assert_eq!(snap.last_reconcile.unwrap().result, Ok("9 issues".into()));
    }

    #[test]
    fn notes_queue_and_drop_when_full() {
        let (health, mut rx) = Health::new(at(0));
        for i in 0..100 {
            health.note(format!("n{i}"));
        }
        let mut received = 0;
        while rx.try_recv().is_ok() {
            received += 1;
        }
        assert_eq!(received, NOTE_BACKLOG);
    }
}
