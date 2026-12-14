//! Process-local Turn dispatch reservations and retry state.

use core_contracts::{CancellationToken, SessionId, TurnId};
use std::{
    collections::HashMap,
    hash::Hash,
    time::{Duration, Instant},
};

const RETRY_DELAY: Duration = Duration::from_secs(1);

pub struct DispatchWork<A, P> {
    running: HashMap<SessionId, CancellationToken>,
    blocked: HashMap<(TurnId, i64, Option<A>), Option<Instant>>,
    approvals: HashMap<TurnId, P>,
}

impl<A, P> Default for DispatchWork<A, P> {
    fn default() -> Self {
        Self {
            running: HashMap::new(),
            blocked: HashMap::new(),
            approvals: HashMap::new(),
        }
    }
}

impl<A: Eq + Hash, P> DispatchWork<A, P> {
    pub fn retain_current<'a>(&mut self, turns: impl IntoIterator<Item = (&'a TurnId, i64, bool)>) {
        let current: HashMap<_, _> = turns
            .into_iter()
            .map(|(id, version, waiting)| (id, (version, waiting)))
            .collect();
        self.blocked.retain(|(id, version, _), _| {
            current
                .get(id)
                .is_some_and(|(current, _)| current == version)
        });
        self.approvals
            .retain(|id, _| current.get(id).is_some_and(|(_, waiting)| *waiting));
    }

    pub fn reserve(
        &mut self,
        session: &SessionId,
        turn: &TurnId,
        version: i64,
        running: bool,
        approval: Option<A>,
    ) -> Option<CancellationToken> {
        if !(running || approval.is_some())
            || self.running.contains_key(session)
            || self
                .blocked
                .get(&(turn.clone(), version, approval))
                .is_some_and(|retry| retry.is_none_or(|deadline| Instant::now() < deadline))
        {
            return None;
        }
        let cancel = CancellationToken::new();
        self.running.insert(session.clone(), cancel.clone());
        Some(cancel)
    }

    pub fn release(&mut self, session: &SessionId) {
        self.running.remove(session);
    }

    pub fn block(&mut self, turn: TurnId, version: i64, approval: Option<A>, retry: bool) {
        self.blocked.insert(
            (turn, version, approval),
            retry.then(|| Instant::now() + RETRY_DELAY),
        );
    }

    pub fn keep_approval(&mut self, turn: TurnId, pending: P) {
        self.approvals.insert(turn, pending);
    }

    pub fn cancel_running(&self) {
        for cancel in self.running.values() {
            cancel.cancel();
        }
    }
}
