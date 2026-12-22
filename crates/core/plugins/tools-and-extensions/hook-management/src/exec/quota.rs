//! Bounded, cancellation-safe round-robin allocation across active sessions.
use hook_management_contracts::HookError;
use std::{
    collections::{HashMap, VecDeque},
    sync::{Arc, Mutex, Weak},
};
use tokio::sync::oneshot;
const MAX_INFLIGHT: usize = 64;
const QUEUE_CAPACITY: usize = 256;
#[derive(Default)]
struct Lane {
    running: usize,
    queue: VecDeque<(u64, tokio::time::Instant, oneshot::Sender<Permit>)>,
}
#[derive(Default)]
struct State {
    closed: bool,
    next: u64,
    running: usize,
    lanes: HashMap<String, Lane>,
    order: VecDeque<String>,
}
struct Inner {
    capacity: usize,
    state: Mutex<State>,
}
#[derive(Clone)]
pub(crate) struct FairQuota(Arc<Inner>);
pub(crate) struct Permit {
    inner: Arc<Inner>,
    session: String,
    active: bool,
}
struct Waiting {
    inner: Weak<Inner>,
    session: String,
    id: u64,
}
pub(crate) struct Admission {
    recv: oneshot::Receiver<Permit>,
    waiting: Waiting,
}
impl Admission {
    pub async fn wait(self) -> Result<Permit, HookError> {
        let Admission { recv, waiting } = self;
        let result = recv.await.map_err(|_| HookError::Retired);
        drop(waiting);
        result
    }
}
impl FairQuota {
    pub fn new(capacity: usize) -> Self {
        Self(Arc::new(Inner {
            capacity,
            state: Mutex::new(State::default()),
        }))
    }
    /// Reserve a whole new batch atomically; accepted background work never faces overload again.
    pub fn admit(&self, session: &str, count: usize) -> Result<Vec<Admission>, HookError> {
        let mut state = self.0.state.lock().unwrap();
        if state.closed {
            return Err(HookError::Retired);
        }
        let queued = state
            .lanes
            .values()
            .map(|lane| lane.queue.len())
            .sum::<usize>();
        if count > self.0.capacity + QUEUE_CAPACITY
            || state.running + queued + count > self.0.capacity + QUEUE_CAPACITY
        {
            return Err(HookError::Overload);
        }
        let active = state
            .lanes
            .values()
            .filter(|lane| lane.running > 0 || !lane.queue.is_empty())
            .count()
            + usize::from(count > 0 && !state.lanes.contains_key(session));
        let share = self.0.capacity.div_ceil(active.max(1)).max(1);
        let eligible = state
            .lanes
            .iter()
            .map(|(key, lane)| {
                (lane.queue.len() + if key == session { count } else { 0 })
                    .min(share.saturating_sub(lane.running))
            })
            .sum::<usize>()
            + if state.lanes.contains_key(session) {
                0
            } else {
                count.min(share)
            };
        let grantable = eligible.min(self.0.capacity - state.running);
        if queued + count - grantable > QUEUE_CAPACITY {
            return Err(HookError::Overload);
        }
        let mut tickets = Vec::with_capacity(count);
        if count > 0 && !state.order.iter().any(|key| key == session) {
            state.order.push_back(session.into());
        }
        for _ in 0..count {
            state.next += 1;
            let id = state.next;
            let (send, recv) = oneshot::channel();
            state
                .lanes
                .entry(session.into())
                .or_default()
                .queue
                .push_back((id, tokio::time::Instant::now(), send));
            tickets.push(Admission {
                recv,
                waiting: Waiting {
                    inner: Arc::downgrade(&self.0),
                    session: session.into(),
                    id,
                },
            });
        }
        drop(state);
        pump(&self.0);
        Ok(tickets)
    }
    #[cfg(test)]
    pub async fn acquire(&self, session: &str) -> Result<Permit, HookError> {
        self.admit(session, 1)?.pop().unwrap().wait().await
    }
    #[cfg(test)]
    pub fn close(&self) {
        let pending = {
            let mut state = self.0.state.lock().unwrap();
            state.closed = true;
            state.order.clear();
            state
                .lanes
                .values_mut()
                .flat_map(|lane| lane.queue.drain(..).map(|(_, _, send)| send))
                .collect::<Vec<_>>()
        };
        drop(pending);
    }
}
fn pump(inner: &Arc<Inner>) {
    let mut state = inner.state.lock().unwrap();
    if state.closed {
        return;
    }
    while state.running < inner.capacity {
        let active = state
            .lanes
            .values()
            .filter(|lane| lane.running > 0 || !lane.queue.is_empty())
            .count()
            .max(1);
        let share = inner.capacity.div_ceil(active).max(1);
        let rounds = state.order.len();
        let mut selected = state
            .lanes
            .iter()
            .filter_map(|(session, lane)| {
                lane.queue
                    .front()
                    .filter(|(_, since, _)| since.elapsed() >= std::time::Duration::from_secs(60))
                    .map(|(_, since, _)| (session.clone(), *since))
            })
            .min_by_key(|(_, since)| *since)
            .map(|(session, _)| session);
        if selected.is_some() {
            agent_telemetry::event!(Debug, "hook.queue.fairness_boost");
            tracing::debug!("hook.queue.fairness_boost");
        }
        for _ in 0..if selected.is_some() { 0 } else { rounds } {
            let session = state.order.pop_front().unwrap();
            let lane = state.lanes.get(&session).unwrap();
            let eligible = lane.running < share && !lane.queue.is_empty();
            state.order.push_back(session.clone());
            if eligible {
                selected = Some(session);
                break;
            }
        }
        let Some(session) = selected else { break };
        let (_, _, send) = state
            .lanes
            .get_mut(&session)
            .unwrap()
            .queue
            .pop_front()
            .unwrap();
        state.running += 1;
        state.lanes.get_mut(&session).unwrap().running += 1;
        if let Err(mut permit) = send.send(Permit {
            inner: inner.clone(),
            session: session.clone(),
            active: true,
        }) {
            permit.active = false;
            state.running -= 1;
            state.lanes.get_mut(&session).unwrap().running -= 1;
        }
    }
    state
        .lanes
        .retain(|_, lane| lane.running > 0 || !lane.queue.is_empty());
    let retained: std::collections::HashSet<_> = state.lanes.keys().cloned().collect();
    state.order.retain(|key| retained.contains(key));
}
impl Drop for Waiting {
    fn drop(&mut self) {
        if let Some(inner) = self.inner.upgrade() {
            let mut state = inner.state.lock().unwrap();
            if let Some(lane) = state.lanes.get_mut(&self.session) {
                lane.queue.retain(|(id, _, _)| *id != self.id);
            }
            drop(state);
            pump(&inner);
        }
    }
}
impl Drop for Permit {
    fn drop(&mut self) {
        if self.active {
            let mut state = self.inner.state.lock().unwrap();
            state.running -= 1;
            if let Some(lane) = state.lanes.get_mut(&self.session) {
                lane.running -= 1;
            }
            drop(state);
            pump(&self.inner);
        }
    }
}
#[cfg(test)]
#[path = "../../tests/unit/hooks/quota.rs"]
mod tests;

pub(crate) fn process_quota() -> FairQuota {
    static QUOTA: std::sync::OnceLock<FairQuota> = std::sync::OnceLock::new();
    QUOTA.get_or_init(|| FairQuota::new(MAX_INFLIGHT)).clone()
}
