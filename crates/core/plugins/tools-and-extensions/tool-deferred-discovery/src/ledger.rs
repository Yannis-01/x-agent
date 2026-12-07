//! Session-scoped discovery ledger.
//!
//! `ToolSearch` registers every hit it returned for the calling session;
//! `ExecuteTool` consults the ledger before forwarding. The ledger lives in the
//! plugin and is released with its Cordis generation. It never grants access:
//! the runtime still revalidates policy and registration on every invocation.

use core_contracts::SessionId;
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Mutex,
};

#[derive(Default)]
struct State {
    sessions: BTreeMap<SessionId, BTreeSet<String>>,
}

/// Per-session set of tool names that `ToolSearch` has returned.
#[derive(Default)]
pub struct DiscoveryLedger {
    state: Mutex<State>,
}

impl DiscoveryLedger {
    pub fn new() -> Self {
        Self::default()
    }

    /// Record hits for one session. Returns the names that were newly added.
    pub fn register(
        &self,
        session: &SessionId,
        names: impl IntoIterator<Item = String>,
    ) -> Vec<String> {
        let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        let set = state.sessions.entry(session.clone()).or_default();
        names
            .into_iter()
            .filter(|name| set.insert(name.clone()))
            .collect()
    }

    /// Whether this session has already seen this name in a `ToolSearch` result.
    pub fn contains(&self, session: &SessionId, name: &str) -> bool {
        self.state
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .sessions
            .get(session)
            .is_some_and(|names| names.contains(name))
    }

    /// Names discovered for one session, in stable order.
    pub fn discovered(&self, session: &SessionId) -> BTreeSet<String> {
        self.state
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .sessions
            .get(session)
            .cloned()
            .unwrap_or_default()
    }

    /// Drop all state for one session.
    pub fn forget(&self, session: &SessionId) {
        self.state
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .sessions
            .remove(session);
    }

    pub fn len(&self) -> usize {
        self.state
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .sessions
            .len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

#[cfg(test)]
#[path = "../tests/unit/ledger/tests.rs"]
mod tests;
