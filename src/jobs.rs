//! The work queue.
//!
//! Everything that changes Discord goes through one queue drained by one
//! worker, so two events about the same issue can never race to create two
//! posts.

use std::time::Duration;

use tokio::sync::mpsc;

use crate::github::event::Event;

#[derive(Debug)]
pub enum Job {
    Event(Box<Event>),
    /// Bring every open item and the latest releases in line with GitHub.
    Reconcile,
    /// Recount one linked GitHub user and update their roles.
    Recount {
        github_user_id: u64,
    },
    /// Recount every linked user.
    RecountAll,
}

#[derive(Debug, Clone, Copy, thiserror::Error)]
#[error("the work queue has shut down")]
pub struct QueueClosed;

#[derive(Debug, Clone)]
pub struct Jobs {
    tx: mpsc::Sender<Job>,
}

/// GitHub's search index lags the event that changed it, so a recount right
/// after a merge can miss the merge.
pub const SEARCH_INDEX_LAG: Duration = Duration::from_secs(90);

impl Jobs {
    #[must_use]
    pub fn channel(capacity: usize) -> (Self, mpsc::Receiver<Job>) {
        let (tx, rx) = mpsc::channel(capacity);
        (Self { tx }, rx)
    }

    /// # Errors
    ///
    /// Fails once the worker has stopped.
    pub async fn send(&self, job: Job) -> Result<(), QueueClosed> {
        self.tx.send(job).await.map_err(|_| QueueClosed)
    }

    /// Queues `job` after `delay`, without blocking the caller.
    pub fn send_later(&self, job: Job, delay: Duration) {
        let tx = self.tx.clone();
        tokio::spawn(async move {
            tokio::time::sleep(delay).await;
            // A closed queue means shutdown; dropping the job is correct.
            let _ = tx.send(job).await;
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn delayed_jobs_arrive_after_the_delay() {
        let (jobs, mut rx) = Jobs::channel(4);
        jobs.send_later(Job::RecountAll, Duration::from_secs(90));
        tokio::time::sleep(Duration::from_secs(89)).await;
        assert!(rx.try_recv().is_err());
        tokio::time::sleep(Duration::from_secs(2)).await;
        assert!(matches!(rx.recv().await, Some(Job::RecountAll)));
    }

    #[tokio::test]
    async fn send_fails_after_shutdown() {
        let (jobs, rx) = Jobs::channel(1);
        drop(rx);
        assert!(jobs.send(Job::Reconcile).await.is_err());
    }
}
