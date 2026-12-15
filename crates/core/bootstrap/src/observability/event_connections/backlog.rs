//! 每个服务实例只聚合仍活跃的事件投递。

use super::Transport;
use crate::status_observation::{EventDeliveryObservation, TransportBacklog};
use codeagent_plugin_session_management::storage::{MAX_EVENT_HEAD_BATCH, StorageResult};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{
        Arc, Mutex,
        atomic::{AtomicI64, Ordering},
    },
};

#[cfg(test)]
#[path = "../../../tests/unit/observability/event_connections/backlog/tests.rs"]
mod tests;

#[derive(Clone, Default)]
pub(crate) struct EventBacklog(Arc<Mutex<ActiveConnections>>);

#[derive(Default)]
struct ActiveConnections {
    next: u64,
    connections: BTreeMap<u64, Position>,
}

struct Position {
    transport: Transport,
    session: Arc<str>,
    delivered: Arc<AtomicI64>,
}

pub(super) struct CursorLease {
    backlog: EventBacklog,
    id: u64,
    delivered: Arc<AtomicI64>,
}

impl EventBacklog {
    pub(super) fn track(
        &self,
        transport: Transport,
        session: &str,
        start: i64,
    ) -> Option<CursorLease> {
        let mut active = self.0.lock().ok()?;
        let id = active.next;
        active.next = id.checked_add(1)?;
        let delivered = Arc::new(AtomicI64::new(start.max(0)));
        active.connections.insert(
            id,
            Position {
                transport,
                session: Arc::from(session),
                delivered: delivered.clone(),
            },
        );
        Some(CursorLease {
            backlog: self.clone(),
            id,
            delivered,
        })
    }

    pub(crate) fn observe(
        &self,
        read_heads: impl FnOnce(&[Arc<str>]) -> StorageResult<Vec<Option<i64>>>,
    ) -> Option<EventDeliveryObservation> {
        let sessions = {
            let active = self.0.lock().ok()?;
            let mut sessions = BTreeSet::new();
            for position in active.connections.values() {
                sessions.insert(position.session.clone());
                if sessions.len() == MAX_EVENT_HEAD_BATCH {
                    break;
                }
            }
            sessions.into_iter().collect::<Vec<_>>()
        };
        // 所有提交头取自同一有界快照。SQLite 读取期间不持有跟踪锁。
        let values = if sessions.is_empty() {
            Vec::new()
        } else {
            read_heads(&sessions).ok()?
        };
        if sessions.len() != values.len() {
            return None;
        }
        let heads: BTreeMap<_, _> = sessions
            .into_iter()
            .zip(values)
            // 没有持久事件头的会话（例如只写转录的 V2 会话）待办为 0，同样参与采样。
            .map(|(session, head)| (session, head.unwrap_or(0)))
            .collect();
        let active = self.0.lock().ok()?;
        let mut by_transport = [TransportBacklog::default(); Transport::ALL.len()];
        for position in active.connections.values() {
            let sample = &mut by_transport[position.transport as usize];
            sample.active_connections += 1;
            let Some(head) = heads.get(&position.session) else {
                continue;
            };
            let delivered = position.delivered.load(Ordering::Relaxed);
            let pending = u64::try_from(head.saturating_sub(delivered)).unwrap_or(0);
            sample.sampled_connections += 1;
            sample.pending_durable_events = sample.pending_durable_events.saturating_add(pending);
            sample.max_pending_durable_events = sample.max_pending_durable_events.max(pending);
        }
        let [sse, native_websocket, browser_websocket] = by_transport;
        Some(EventDeliveryObservation {
            sse,
            native_websocket,
            browser_websocket,
        })
    }
}

impl CursorLease {
    pub(super) fn advance(&self, sequence: i64) {
        self.delivered.fetch_max(sequence, Ordering::Relaxed);
    }

    pub(super) fn rebase(&self, sequence: i64) {
        // 只有已发出成功回执的显式重订可以回拨，待重放事实须重新计入。
        self.delivered.store(sequence.max(0), Ordering::Relaxed);
    }
}

impl Drop for CursorLease {
    fn drop(&mut self) {
        if let Ok(mut active) = self.backlog.0.lock() {
            active.connections.remove(&self.id);
        }
    }
}
