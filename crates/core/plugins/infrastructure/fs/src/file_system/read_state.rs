//! Per-session read-before-write baselines recorded under the target lock.

use core_contracts::{
    SessionId,
    fs::{FsMutationOwner, FsReadState, FsTarget, FsTargetKey, FsVersion},
};
use std::{
    collections::HashMap,
    sync::{
        Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::Instant,
};

/// Upper bound on tracked sessions; the least recently touched one is dropped first.
const MAX_SESSIONS: usize = 1024;

/// Version a record carries after a third-party edit invalidated it. Real
/// versions are `"{dev}:{ino}:..."`, so this value never collides.
pub(crate) fn stale_version() -> FsVersion {
    FsVersion::new("stale")
}

pub(crate) struct ReadStateLimits {
    pub max_entries: usize,
    pub max_bytes: usize,
}

/// Read records keyed by session, then by target. Every method takes the table
/// lock only long enough to mutate the map; callers hold the target lock around
/// `record` so a record can never race a committed write.
pub(crate) struct ReadStateStore {
    limits: ReadStateLimits,
    sessions: Mutex<HashMap<SessionId, SessionState>>,
    evicted: AtomicU64,
}

struct SessionState {
    generation: u64,
    entries: Vec<Entry>,
    bytes: usize,
    touched: Instant,
}

struct Entry {
    key: FsTargetKey,
    state: FsReadState,
    bytes: usize,
}

/// Captured when a model-driven read starts. A record is accepted only while the
/// session generation still matches, so a read that was in flight when its
/// session ended cannot rebuild a baseline.
#[derive(Clone, Debug)]
pub(crate) struct ReadTicket {
    session: SessionId,
    generation: u64,
}

impl ReadStateStore {
    pub(crate) fn new(limits: ReadStateLimits) -> Self {
        Self {
            limits,
            sessions: Mutex::new(HashMap::new()),
            evicted: AtomicU64::new(0),
        }
    }

    /// Opens a read for the owner's session, creating the session entry so that a
    /// later `end_session` bumps its generation.
    pub(crate) fn begin(&self, owner: &FsMutationOwner) -> Option<ReadTicket> {
        if owner.session_id.is_empty() {
            return None;
        }
        let mut sessions = self.lock();
        if !sessions.contains_key(&owner.session_id)
            && sessions.len() >= MAX_SESSIONS
            && let Some(oldest) = sessions
                .iter()
                .min_by_key(|(_, state)| state.touched)
                .map(|(session, _)| session.clone())
        {
            sessions.remove(&oldest);
        }
        let state = sessions
            .entry(owner.session_id.clone())
            .or_insert_with(|| SessionState {
                generation: 0,
                entries: Vec::new(),
                bytes: 0,
                touched: Instant::now(),
            });
        state.touched = Instant::now();
        Some(ReadTicket {
            session: owner.session_id.clone(),
            generation: state.generation,
        })
    }

    /// Records a baseline for the ticket's session. Returns false when the
    /// session ended since the ticket was issued or the entry exceeds the byte
    /// limit; nothing is recorded in either case.
    pub(crate) fn record(
        &self,
        ticket: &ReadTicket,
        target: &FsTarget,
        state: FsReadState,
        bytes: usize,
    ) -> bool {
        if bytes > self.limits.max_bytes {
            return false;
        }
        let mut sessions = self.lock();
        let Some(session) = sessions.get_mut(&ticket.session) else {
            return false;
        };
        if session.generation != ticket.generation {
            return false;
        }
        let key = target.key().clone();
        if let Some(index) = session.entries.iter().position(|entry| entry.key == key) {
            let previous = session.entries.remove(index);
            session.bytes = session.bytes.saturating_sub(previous.bytes);
        }
        session.bytes += bytes;
        session.entries.push(Entry { key, state, bytes });
        session.touched = Instant::now();
        let evicted = Self::trim(session, &self.limits);
        if evicted != 0 {
            self.evicted.fetch_add(evicted as u64, Ordering::Relaxed);
        }
        true
    }

    /// The owner's baseline for the target, marking it as most recently used.
    pub(crate) fn probe(&self, owner: &FsMutationOwner, target: &FsTarget) -> Option<FsReadState> {
        let mut sessions = self.lock();
        let session = sessions.get_mut(&owner.session_id)?;
        let index = session
            .entries
            .iter()
            .position(|entry| entry.key == *target.key())?;
        let entry = session.entries.remove(index);
        session.touched = Instant::now();
        let state = entry.state.clone();
        session.entries.push(entry);
        Some(state)
    }

    /// Marks every session's record of the target stale, for example after a
    /// trusted direct edit that no session read. The record stays so that a later
    /// model-driven write reports `StaleVersion` rather than `NotObserved`.
    pub(crate) fn invalidate_target(&self, target: &FsTarget) {
        let mut sessions = self.lock();
        for session in sessions.values_mut() {
            for entry in &mut session.entries {
                if entry.key == *target.key() {
                    entry.state.version = stale_version();
                }
            }
        }
    }

    /// Bumps the session generation and forgets its records. Reads that began
    /// before this call can no longer record.
    pub(crate) fn end_session(&self, session: SessionId) {
        let mut sessions = self.lock();
        if let Some(state) = sessions.get_mut(&session) {
            state.generation = state.generation.wrapping_add(1);
            state.entries.clear();
            state.bytes = 0;
        }
    }

    pub(crate) fn evicted(&self) -> u64 {
        self.evicted.load(Ordering::Relaxed)
    }

    pub(crate) fn entries(&self) -> usize {
        self.lock().values().map(|state| state.entries.len()).sum()
    }

    fn trim(session: &mut SessionState, limits: &ReadStateLimits) -> usize {
        let mut evicted = 0;
        while session.entries.len() > limits.max_entries || session.bytes > limits.max_bytes {
            let Some(bytes) = session.entries.first().map(|entry| entry.bytes) else {
                break;
            };
            session.entries.remove(0);
            session.bytes = session.bytes.saturating_sub(bytes);
            evicted += 1;
        }
        evicted
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<SessionId, SessionState>> {
        self.sessions
            .lock()
            .unwrap_or_else(|error| error.into_inner())
    }
}

#[cfg(test)]
#[path = "../../tests/unit/file_system/read_state.rs"]
mod tests;
