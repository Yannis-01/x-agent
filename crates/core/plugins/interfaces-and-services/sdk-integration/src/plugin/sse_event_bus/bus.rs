//! EventBus：领域事件通知广播与 token 定向通道。
//!
//! 分发模型（单频道）：
//! - 非流式通知：领号（短锁）→ 全局 broadcast（收端过滤），恒瞬态——不持久化、
//!   不回放，恢复统一走权威快照。复杂度 O(在线流数 × 事件数)，单机规模充裕。
//! - 流式增量（`STREAMING_EVENT_TYPES`）：不走全局 broadcast，按 `session_id`
//!   路由到专属定向通道，复杂度 O(1)；lagging 即丢，由收端推 stream_reset 信号
//!   触发快照对齐。
//!
//! 云化扩展点：多租户/大规模并发演进为按 directory 分桶的多频道架构时，
//! 端口契约不变，仅切换本模块内部实现。

use super::epoch::EpochManager;
use core_contracts::sse_event::{
    EventAppendError, EventAppendInput, EventAppendReceipt, EventRegistration, ServerEvent,
    is_streaming_event_type,
};
use sdk_integration_contracts::services::sse_event::SseEventBusBackend;
use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex, RwLock,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};
use tokio::sync::broadcast::{self, Sender};

/// 非流式通知全局广播容量。
pub const BROADCAST_CAPACITY: usize = 4096;
/// 流式增量定向通道容量。token 级瞬态，lagging 即丢（收端推 stream_reset）。
pub const STREAMING_CHANNEL_CAPACITY: usize = 512;

const MAX_EVENT_SEQUENCE: u64 = i64::MAX as u64;

/// 事件监听器：进程内扩展钩子，事件发布后同步回调。
pub type EventListener = Box<dyn Fn(&ServerEvent) + Send + Sync>;

/// EventBus 构造参数。
#[derive(Clone, Debug, Default)]
pub struct EventBusOptions {
    /// 要求事件自带路由上下文（有会话的事件必须携带 directory/ownerID）。
    pub require_source_context: bool,
}

/// SSE 事件总线。
///
/// 对外经 `sdk_integration_contracts::services::sse_event::SseEventBusService` 端口
/// 消费（平台内部槽）；HTTP 流经 `super::sse_stream` 工厂订阅；领域事件经
/// `super::mapping` 映射汇入。总线不反向依赖任何业务域。
pub struct EventBus {
    require_source_context: bool,
    broadcast_tx: RwLock<Option<Sender<ServerEvent>>>,
    // 流式增量 per-session 定向通道，惰性创建，无订阅者时由退订方触发清理。
    streaming_channels: RwLock<HashMap<String, Sender<ServerEvent>>>,
    listeners: Arc<RwLock<Vec<Arc<dyn Fn(&ServerEvent) + Send + Sync>>>>,
    sequence: AtomicU64,
    /// 通知链短锁：领号 → 广播，保证广播严格按全局序号有序。
    notify_lock: Mutex<()>,
    retired: AtomicBool,
    retirement_tx: tokio::sync::watch::Sender<bool>,
    generation: Option<cordis_plugin_sdk::GenerationCancellation>,
    activity: agent_runtime_activity::DetachedWrites,
    epoch: Arc<EpochManager>,
}

impl EventBus {
    /// 装配事件总线：开启新纪元（纪元为总线实例身份，组件重载即换新）。
    pub fn new(options: EventBusOptions) -> std::io::Result<Arc<Self>> {
        Self::new_with_generation(options, None)
    }

    pub(super) fn new_with_generation(
        options: EventBusOptions,
        generation: Option<cordis_plugin_sdk::GenerationCancellation>,
    ) -> std::io::Result<Arc<Self>> {
        let epoch = Arc::new(EpochManager::new()?);
        let (broadcast_tx, _) = broadcast::channel(BROADCAST_CAPACITY);
        Ok(Arc::new(Self {
            require_source_context: options.require_source_context,
            broadcast_tx: RwLock::new(Some(broadcast_tx)),
            streaming_channels: RwLock::new(HashMap::new()),
            listeners: Arc::new(RwLock::new(Vec::new())),
            sequence: AtomicU64::new(0),
            notify_lock: Mutex::new(()),
            retired: AtomicBool::new(false),
            retirement_tx: tokio::sync::watch::channel(false).0,
            generation,
            activity: Default::default(),
            epoch,
        }))
    }

    /// 当前服务纪元（总线实例身份）。
    pub fn current_epoch(&self) -> &str {
        self.epoch.current()
    }

    /// 当前最新事件 ID（快照参考截点与诊断用）。
    pub fn current_event_id(&self) -> String {
        format!(
            "evt_{}_{}",
            self.current_epoch(),
            self.sequence.load(Ordering::Acquire)
        )
    }

    /// 注册进程内监听器（扩展钩子）。
    pub fn add_listener(&self, listener: EventListener) {
        let mut listeners = write_lock(&self.listeners);
        if !self.is_retired() {
            listeners.push(Arc::from(listener));
        }
    }

    /// 注册独立于总线代次的监听租约；慢回调仅占用发布工作线程。
    pub fn add_scoped_listener(&self, listener: EventListener) -> EventRegistration {
        let listener: Arc<dyn Fn(&ServerEvent) + Send + Sync> = Arc::from(listener);
        let mut listeners = write_lock(&self.listeners);
        if !self.is_retired() {
            listeners.push(listener.clone());
        }
        registration(&self.listeners, &listener)
    }

    pub(super) async fn retire(&self) {
        self.retired.store(true, Ordering::Release);
        self.retirement_tx.send_replace(true);
        self.activity.close_and_drain().await;
        write_lock(&self.broadcast_tx).take();
        write_lock(&self.streaming_channels).clear();
        write_lock(&self.listeners).clear();
    }

    /// 追加事件并实时分发。
    fn append_event(
        &self,
        input: EventAppendInput,
    ) -> Result<EventAppendReceipt, EventAppendError> {
        let _activity = self.activity.admit().ok_or(EventAppendError::Retired)?;
        let streaming = is_streaming_event_type(&input.event_type);
        // 上下文规则：有会话的事件必须自带路由属性（directory/ownerID 由源头填入 payload）。
        if self.require_source_context
            && input
                .session_id
                .as_deref()
                .is_some_and(|session| !session.is_empty())
            && ["directory", "ownerID"].iter().any(|key| {
                input
                    .payload
                    .get(key)
                    .and_then(serde_json::Value::as_str)
                    .is_none_or(str::is_empty)
            })
        {
            return Err(EventAppendError::InvalidContext);
        }
        let _notify_guard = if streaming {
            None
        } else {
            Some(
                self.notify_lock
                    .lock()
                    .unwrap_or_else(|error| error.into_inner()),
            )
        };
        if self.is_retired() {
            return Err(EventAppendError::Retired);
        }
        let sequence = self
            .sequence
            .try_update(Ordering::AcqRel, Ordering::Acquire, |sequence| {
                sequence
                    .checked_add(1)
                    .filter(|sequence| *sequence <= MAX_EVENT_SEQUENCE)
            })
            .map_err(|_| EventAppendError::SequenceExhausted)?
            + 1;
        let event = ServerEvent {
            id: format!("evt_{}_{}", self.current_epoch(), sequence),
            sequence,
            event_type: input.event_type,
            session_id: input.session_id,
            parent_session_id: input.parent_session_id,
            payload: input.payload,
            created_at: OffsetDateTime::now_utc()
                .format(&Rfc3339)
                .unwrap_or_else(|_| "1970-01-01T00:00:00Z".into()),
        };
        if is_streaming_event_type(&event.event_type) {
            self.push_streaming(&event);
            return Ok(EventAppendReceipt { event });
        }
        // 顺序：短锁内领号并广播（广播严格按号有序），锁外执行监听器。
        if let Some(sender) = read_lock(&self.broadcast_tx).as_ref() {
            let _ = sender.send(event.clone());
        }
        drop(_notify_guard);
        let listeners = read_lock(&self.listeners).clone();
        for listener in listeners {
            if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| listener(&event))).is_err()
            {
                tracing::warn!(target: "codeagent_sse_event_bus", "event_listener_panicked");
            }
        }
        Ok(EventAppendReceipt { event })
    }

    /// 流式增量走 per-session 定向通道（惰性创建）。
    fn push_streaming(&self, event: &ServerEvent) {
        let Some(session_id) = event.session_id.as_deref() else {
            // 无会话的流式增量没有定向目标，直接丢弃（瞬态，靠终态兜底）。
            return;
        };
        let channel = read_lock(&self.streaming_channels).get(session_id).cloned();
        let Some(channel) = channel else {
            return;
        };
        // lagging 订阅者丢失增量，由收端推 stream_reset 信号触发快照对齐。
        let _ = channel.send(event.clone());
    }
}

/// 锁中毒时恢复数据继续服务：订阅表与通道是缓存，不是权威数据。
fn read_lock<T>(guard: &RwLock<T>) -> std::sync::RwLockReadGuard<'_, T> {
    guard.read().unwrap_or_else(|error| error.into_inner())
}

fn registration<T: ?Sized + Send + Sync + 'static>(
    registry: &Arc<RwLock<Vec<Arc<T>>>>,
    entry: &Arc<T>,
) -> EventRegistration {
    let registry = Arc::downgrade(registry);
    let entry = Arc::downgrade(entry);
    EventRegistration::new(move || {
        if let (Some(registry), Some(entry)) = (registry.upgrade(), entry.upgrade()) {
            write_lock(&registry).retain(|registered| !Arc::ptr_eq(registered, &entry));
        }
    })
}

fn write_lock<T>(guard: &RwLock<T>) -> std::sync::RwLockWriteGuard<'_, T> {
    guard.write().unwrap_or_else(|error| error.into_inner())
}

impl SseEventBusBackend for EventBus {
    fn streaming_channels_count(&self) -> usize {
        read_lock(&self.streaming_channels).len()
    }

    fn append(&self, input: EventAppendInput) -> Result<EventAppendReceipt, EventAppendError> {
        self.append_event(input)
    }

    fn is_retired(&self) -> bool {
        self.retired.load(Ordering::Acquire)
            || self
                .generation
                .as_ref()
                .is_some_and(|generation| generation.is_cancelled())
    }

    fn retirement(&self) -> tokio::sync::watch::Receiver<bool> {
        self.retirement_tx.subscribe()
    }

    fn subscribe(&self) -> broadcast::Receiver<ServerEvent> {
        if !self.is_retired() {
            if let Some(sender) = read_lock(&self.broadcast_tx).as_ref() {
                return sender.subscribe();
            }
        }
        broadcast::channel(BROADCAST_CAPACITY).1
    }

    fn subscribe_streaming(&self, session_id: &str) -> broadcast::Receiver<ServerEvent> {
        let mut channels = write_lock(&self.streaming_channels);
        if self.is_retired() {
            return broadcast::channel(STREAMING_CHANNEL_CAPACITY).1;
        }
        channels
            .entry(session_id.to_owned())
            .or_insert_with(|| broadcast::channel(STREAMING_CHANNEL_CAPACITY).0)
            .subscribe()
    }

    fn unsubscribe_streaming(&self, session_id: &str) {
        let mut channels = write_lock(&self.streaming_channels);
        if let Some(channel) = channels.get(session_id) {
            // 退订方持有的 Receiver 已先行销毁；无订阅者的空通道直接移除。
            if channel.receiver_count() == 0 {
                channels.remove(session_id);
            }
        }
    }

    fn epoch(&self) -> String {
        self.current_epoch().to_owned()
    }

    fn current_event_id(&self) -> String {
        self.current_event_id()
    }
}
#[cfg(test)]
#[path = "../../../tests/unit/plugin/sse_event_bus/bus.rs"]
mod bus_tests;
