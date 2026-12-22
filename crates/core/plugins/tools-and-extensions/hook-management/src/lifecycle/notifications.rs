//! Owned pending deliveries are distinct from the ready session-notification queue.
use hook_management_contracts::{ExecuteCodeAgentHookRequest, HookNotifications, HookResult};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    sync::Mutex,
};
const NOTIFICATION_CAPACITY: usize = 16;
const PENDING_CAPACITY: usize = 32;
#[derive(Default)]
struct Session {
    barrier_open: bool,
    running: HashSet<String>,
    pending: VecDeque<HookResult>,
    ready: VecDeque<HookResult>,
}
#[derive(Default)]
struct State {
    closed: bool,
    sessions: HashMap<String, Session>,
}
#[derive(Default)]
pub(crate) struct Notifications(Mutex<State>);
impl Notifications {
    pub fn enqueue(
        &self,
        request: &ExecuteCodeAgentHookRequest,
        mut result: HookResult,
        closed: &tokio::sync::watch::Receiver<bool>,
    ) {
        let mut state = self.0.lock().unwrap();
        if state.closed || *closed.borrow() {
            return;
        }
        let session = state
            .sessions
            .entry(request.session_id.clone())
            .or_insert_with(|| Session {
                barrier_open: request.hook_name != "SessionStart",
                ..Default::default()
            });
        let target = request
            .invocation_id
            .as_ref()
            .filter(|id| session.running.contains(*id))
            .cloned();
        if target.is_none() {
            agent_telemetry::event!(Debug, "hook.rewake.target_invocation_gone");
            tracing::debug!("hook.rewake.target_invocation_gone");
        }
        if session
            .pending
            .iter()
            .chain(session.ready.iter())
            .any(|pending| {
                pending.hook_id == result.hook_id && pending.target_invocation_id == target
            })
        {
            agent_telemetry::event!(Warn, "hook.rewake.duplicate");
            tracing::warn!("hook.rewake.duplicate");
            return;
        }
        result.target_invocation_id = target;
        if session.barrier_open {
            ready(session, result);
        } else {
            if session.pending.len() == PENDING_CAPACITY {
                session.pending.pop_front();
                agent_telemetry::event!(Warn, "hook.rewake.queue_overflow");
                tracing::warn!("hook.rewake.queue_overflow");
            }
            session.pending.push_back(result);
        }
    }
    pub fn end_session(&self, id: &str) {
        self.0.lock().unwrap().sessions.remove(id);
    }
    pub fn clear(&self) {
        let mut state = self.0.lock().unwrap();
        state.closed = true;
        state.sessions.clear();
    }
}
fn ready(session: &mut Session, result: HookResult) {
    if session.ready.len() == NOTIFICATION_CAPACITY {
        agent_telemetry::event!(Warn, "hook.rewake.queue_overflow");
        tracing::warn!("hook.rewake.queue_overflow");
        return;
    }
    session.ready.push_back(result);
}
impl HookNotifications for Notifications {
    fn set_session_state(&self, id: &str, barrier_open: bool, running: Vec<String>) {
        let mut state = self.0.lock().unwrap();
        if state.closed {
            return;
        }
        let session = state.sessions.entry(id.into()).or_default();
        session.barrier_open = barrier_open;
        session.running = running.into_iter().collect();
        let mut seen = HashSet::new();
        let mut retain = |notification: &mut HookResult| {
            if notification
                .target_invocation_id
                .as_ref()
                .is_some_and(|id| !session.running.contains(id))
            {
                notification.target_invocation_id = None;
                agent_telemetry::event!(Debug, "hook.rewake.target_invocation_gone");
                tracing::debug!("hook.rewake.target_invocation_gone");
            }
            seen.insert((
                notification.hook_id.clone(),
                notification.target_invocation_id.clone(),
            ))
        };
        session.ready.retain_mut(&mut retain);
        session.pending.retain_mut(&mut retain);
        if barrier_open {
            while let Some(notification) = session.pending.pop_front() {
                ready(session, notification);
            }
        }
    }
    fn take_next(&self, id: &str) -> Option<HookResult> {
        let mut state = self.0.lock().unwrap();
        if state.closed {
            return None;
        }
        let session = state.sessions.get_mut(id)?;
        if !session.barrier_open {
            return None;
        }
        session.ready.pop_front()
    }
}

#[cfg(test)]
#[path = "../../tests/unit/lifecycle/notifications.rs"]
mod tests;
