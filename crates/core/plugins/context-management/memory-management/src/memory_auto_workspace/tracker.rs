//! Per-session in-flight extraction trackers used for session close draining.

use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use tokio::sync::Notify;

/// Per-session tracker counting in-flight extraction tasks.
#[derive(Default)]
pub struct SessionTracker {
    in_flight: AtomicUsize,
    notify: Notify,
}

impl SessionTracker {
    /// Mark one extraction task as in-flight.
    pub fn begin(self: &Arc<Self>) -> TrackerGuard {
        self.in_flight.fetch_add(1_usize, Ordering::SeqCst);
        TrackerGuard {
            tracker: Arc::clone(self),
        }
    }

    /// Wait until no in-flight extraction remains or timeout expires.
    pub async fn drain(&self, timeout: Duration) {
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            if self.in_flight.load(Ordering::SeqCst) == 0_usize {
                return;
            }
            let notified = self.notify.notified();
            if tokio::time::timeout_at(deadline, notified).await.is_err() {
                return;
            }
        }
    }
}

/// RAII guard decrementing the in-flight count on drop.
pub struct TrackerGuard {
    tracker: Arc<SessionTracker>,
}

impl Drop for TrackerGuard {
    fn drop(&mut self) {
        if self.tracker.in_flight.fetch_sub(1_usize, Ordering::SeqCst) == 1_usize {
            self.tracker.notify.notify_waiters();
        }
    }
}

/// Session tracker registry.
#[derive(Default)]
pub struct Trackers {
    sessions: Mutex<HashMap<String, Arc<SessionTracker>>>,
}

impl Trackers {
    /// Get or create a tracker for one session.
    pub fn get(&self, session_id: &str) -> Arc<SessionTracker> {
        let mut guard = self
            .sessions
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard
            .entry(session_id.to_owned())
            .or_insert_with(|| Arc::new(SessionTracker::default()))
            .clone()
    }

    /// Remove a session tracker.
    pub fn remove(&self, session_id: &str) {
        self.sessions
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(session_id);
    }

    /// Snapshot of all live trackers.
    pub fn all(&self) -> Vec<Arc<SessionTracker>> {
        self.sessions
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .values()
            .cloned()
            .collect()
    }
}
