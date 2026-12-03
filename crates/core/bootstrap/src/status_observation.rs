//! 将本机只读观测投影到公开状态响应，缺少样本时保留未知。

use crate::observability::event_connections::EventBacklog;
use crate::service::builtin_runtime::BuiltinRuntimeObserver;
use codeagent_plugin_session_management::storage::SqliteStore;
use serde::Serialize;
use std::{fs::File, sync::Arc};

#[derive(Serialize)]
pub struct RuntimeObservations {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub event_bus: Option<core_contracts::sse_event::SseEventBusObservation>,
    pub cordis: CordisObservation,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub activity: Option<ActivityObservation>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sqlite: Option<SqliteObservation>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub event_delivery: Option<EventDeliveryObservation>,
}

#[derive(Serialize)]
pub struct CordisObservation {
    pub active_fibers: usize,
    pub pending_fibers: usize,
    pub transitioning_fibers: usize,
    pub unavailable_fibers: usize,
}

#[derive(Serialize)]
pub struct ActivityObservation {
    pub active_turns: u64,
    pub queued_turns: u64,
}

#[derive(Serialize)]
pub struct SqliteObservation {
    pub allocated_bytes: u64,
    pub reusable_bytes: u64,
}

#[derive(Serialize)]
pub struct EventDeliveryObservation {
    pub sse: TransportBacklog,
    pub native_websocket: TransportBacklog,
    pub browser_websocket: TransportBacklog,
}

#[derive(Clone, Copy, Default, Serialize)]
pub struct TransportBacklog {
    pub active_connections: u64,
    pub sampled_connections: u64,
    pub pending_durable_events: u64,
    pub max_pending_durable_events: u64,
}

pub(crate) async fn collect(
    observer: BuiltinRuntimeObserver,
    store: Option<SqliteStore>,
    include_activity: bool,
    event_backlog: Option<EventBacklog>,
    instance_lease: Option<Arc<File>>,
) -> RuntimeObservations {
    let health = observer.snapshot();
    let (storage, event_delivery) = match store {
        Some(store) => tokio::task::spawn_blocking(move || {
            // HTTP 等待被撤回时，阻塞读取仍须在当前实例锁内收束。
            let _lease = instance_lease;
            let storage = store.status_observation(include_activity).ok();
            let delivery = event_backlog
                .and_then(|tracker| tracker.observe(|sessions| store.event_heads(sessions)));
            drop(store);
            (storage, delivery)
        })
        .await
        .unwrap_or_default(),
        None => (None, None),
    };
    RuntimeObservations {
        event_bus: None,
        cordis: CordisObservation {
            active_fibers: health.active_fibers,
            pending_fibers: health.pending_fibers,
            transitioning_fibers: health.transitioning_fibers,
            unavailable_fibers: health.unavailable_fibers,
        },
        activity: storage
            .as_ref()
            .and_then(|snapshot| snapshot.activity.as_ref())
            .map(|queue| ActivityObservation {
                active_turns: queue.active_turns,
                queued_turns: queue.queued_turns,
            }),
        sqlite: storage.map(|snapshot| SqliteObservation {
            allocated_bytes: snapshot.allocated_bytes,
            reusable_bytes: snapshot.reusable_bytes,
        }),
        event_delivery,
    }
}
