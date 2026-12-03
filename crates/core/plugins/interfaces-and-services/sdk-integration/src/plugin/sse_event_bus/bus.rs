//! EventBus：事件汇聚、积压维护、订阅分发与回放。
//!
//! 分发模型（单频道）：
//! - 非流式事件：持久化（短期回放窗口）→ per-session 积压区（快速回放缓存）→
//!   全局 broadcast（收端过滤）。复杂度 O(在线流数 × 事件数)，单机规模充裕。
//! - 流式增量（`STREAMING_EVENT_TYPES`）：不进积压区、不持久化、不走全局
//!   broadcast，按 `session_id` 路由到专属定向通道，复杂度 O(1)。
//!
//! 云化扩展点：多租户/大规模并发演进为按 directory 分桶的多频道架构时，
//! 端口契约不变，仅切换本模块内部实现。

use super::{backlog::SessionBacklogs, epoch::EpochManager, transform};
use core_contracts::sse_event::{
    EventAppendError, EventAppendInput, EventAppendReceipt, EventPersistence, EventRegistration,
    EventService, ReplayGate, ReplayStrategy, ReplayTruncated, ServerEvent, TruncationReason,
    is_streaming_event_type, parse_event_cursor,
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

/// 非流式事件全局广播容量。
pub const BROADCAST_CAPACITY: usize = 4096;
/// 流式增量定向通道容量。token 级瞬态，lagging 直接丢，反正不回放。
pub const STREAMING_CHANNEL_CAPACITY: usize = 512;
/// 积压区全局总量上限（与单会话保持 20:1）。
pub const DEFAULT_MAX_BACKLOG: usize = 50_000;
/// 单会话积压上限（保底配额）。
pub const DEFAULT_PER_SESSION_MAX_BACKLOG: usize = 2_500;

const MAX_EVENT_SEQUENCE: u64 = i64::MAX as u64;

/// 事件监听器：进程内扩展钩子，事件发布后同步回调。
pub type EventListener = Box<dyn Fn(&ServerEvent) + Send + Sync>;

/// EventBus 构造参数。
#[derive(Clone, Debug)]
pub struct EventBusOptions {
    pub require_source_context: bool,
    /// 积压区全局总量上限。
    pub max_backlog: usize,
    /// 单会话积压上限。
    pub per_session_max_backlog: usize,
}

impl Default for EventBusOptions {
    fn default() -> Self {
        Self {
            require_source_context: false,
            max_backlog: DEFAULT_MAX_BACKLOG,
            per_session_max_backlog: DEFAULT_PER_SESSION_MAX_BACKLOG,
        }
    }
}

impl EventBusOptions {
    /// 覆盖积压区容量（全局与单会话保持 20:1）。
    pub fn with_backlog_limits(mut self, max_backlog: usize, per_session_max: usize) -> Self {
        self.max_backlog = max_backlog;
        self.per_session_max_backlog = per_session_max;
        self
    }
}

/// SSE 事件总线。
///
/// 对外经 `sdk_integration_contracts::services::SseEventBusService` 端口消费；HTTP 流经
/// `super::sse_stream` 工厂订阅。总线不反向依赖任何业务域。
pub struct EventBus {
    require_source_context: bool,
    backlog: SessionBacklogs,
    event_service: Arc<dyn EventService>,
    broadcast_tx: RwLock<Option<Sender<ServerEvent>>>,
    // 流式增量 per-session 定向通道，惰性创建，无订阅者时由退订方触发清理。
    streaming_channels: RwLock<HashMap<String, Sender<ServerEvent>>>,
    listeners: Arc<RwLock<Vec<Arc<dyn Fn(&ServerEvent) + Send + Sync>>>>,
    gates: Arc<RwLock<Vec<Arc<dyn ReplayGate>>>>,
    sequence: AtomicU64,
    committed_sequence: AtomicU64,
    cache_replays: AtomicU64,
    storage_replays: AtomicU64,
    /// 串行化 durable 发布，保证 sequence、持久化、缓存和广播顺序一致。
    append_lock: Mutex<()>,
    retired: AtomicBool,
    retirement_tx: tokio::sync::watch::Sender<bool>,
    persistence_tx: tokio::sync::watch::Sender<bool>,
    generation: Option<cordis_plugin_sdk::GenerationCancellation>,
    activity: agent_runtime_activity::DetachedWrites,
    epoch: Arc<EpochManager>,
}

impl EventBus {
    /// 装配事件总线：恢复持久化可用性、续接全局序号、开启新纪元。
    pub fn new(
        event_service: Arc<dyn EventService>,
        options: EventBusOptions,
    ) -> std::io::Result<Arc<Self>> {
        Self::new_with_generation(event_service, options, None)
    }

    pub(super) fn new_with_generation(
        event_service: Arc<dyn EventService>,
        options: EventBusOptions,
        generation: Option<cordis_plugin_sdk::GenerationCancellation>,
    ) -> std::io::Result<Arc<Self>> {
        let epoch = Arc::new(EpochManager::new()?);
        event_service.ensure_ready();
        let sequence = event_service.max_sequence();
        let degraded = event_service.degraded();
        let (broadcast_tx, _) = broadcast::channel(BROADCAST_CAPACITY);
        Ok(Arc::new(Self {
            require_source_context: options.require_source_context,
            backlog: SessionBacklogs::new(options.max_backlog, options.per_session_max_backlog),
            event_service,
            broadcast_tx: RwLock::new(Some(broadcast_tx)),
            streaming_channels: RwLock::new(HashMap::new()),
            listeners: Arc::new(RwLock::new(Vec::new())),
            gates: Arc::new(RwLock::new(Vec::new())),
            sequence: AtomicU64::new(sequence),
            committed_sequence: AtomicU64::new(sequence),
            cache_replays: AtomicU64::new(0),
            storage_replays: AtomicU64::new(0),
            append_lock: Mutex::new(()),
            retired: AtomicBool::new(false),
            retirement_tx: tokio::sync::watch::channel(false).0,
            persistence_tx: tokio::sync::watch::channel(degraded).0,
            generation,
            activity: Default::default(),
            epoch,
        }))
    }

    /// 当前服务纪元。
    pub fn current_epoch(&self) -> &str {
        self.epoch.current()
    }

    /// 当前最新事件 ID（截断通知的 current_event_id）。
    pub fn current_event_id(&self) -> String {
        format!(
            "evt_{}_{}",
            self.current_epoch(),
            self.committed_sequence.load(Ordering::Acquire)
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
        write_lock(&self.gates).clear();
        write_lock(&self.listeners).clear();
    }

    /// 追加事件并实时分发。
    fn append_event(
        &self,
        input: EventAppendInput,
    ) -> Result<EventAppendReceipt, EventAppendError> {
        let _activity = self.activity.admit().ok_or(EventAppendError::Retired)?;
        let streaming = is_streaming_event_type(&input.event_type);
        if self.require_source_context
            && (input.session_id.as_deref().is_none_or(str::is_empty)
                || ["directory", "ownerID"].iter().any(|key| {
                    input
                        .payload
                        .get(key)
                        .and_then(serde_json::Value::as_str)
                        .is_none_or(str::is_empty)
                })
                || (!streaming
                    && (input.source_id.as_deref().is_none_or(str::is_empty)
                        || input.source_sequence.is_none())))
        {
            return Err(EventAppendError::InvalidContext);
        }
        let _append_guard = if streaming {
            None
        } else {
            Some(
                self.append_lock
                    .lock()
                    .unwrap_or_else(|error| error.into_inner()),
            )
        };
        if self.is_retired() {
            return Err(EventAppendError::Retired);
        }
        if let Some(source) = input.source_id.as_deref().filter(|_| !streaming) {
            if let Some(event) = self.event_service.find_source(source)? {
                return Ok(EventAppendReceipt {
                    event,
                    persistence: EventPersistence::Persisted,
                });
            }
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
            source_id: input.source_id,
            source_sequence: input.source_sequence,
            id: format!("evt_{}_{sequence}", self.current_epoch()),
            sequence,
            event_type: input.event_type,
            session_id: input.session_id,
            parent_session_id: input.parent_session_id,
            payload: input.payload,
            created_at: OffsetDateTime::now_utc()
                .format(&Rfc3339)
                .unwrap_or_else(|_| "1970-01-01T00:00:00Z".into()),
            replay_strategy: input.replay_strategy,
        };
        if is_streaming_event_type(&event.event_type) {
            self.push_streaming(&event);
            return Ok(EventAppendReceipt {
                event,
                persistence: EventPersistence::LiveOnly,
            });
        }
        // 顺序：持久化回放窗口 → 积压缓存 → 实时广播。
        let persistence = self.event_service.append_confirmed(&event)?;
        let degraded = self.event_service.degraded()
            || (self.event_service.persistent() && persistence == EventPersistence::LiveOnly);
        self.persistence_tx.send_if_modified(|state| {
            if *state == degraded {
                false
            } else {
                *state = degraded;
                true
            }
        });
        if event.event_type == "session.deleted" {
            if let Some(session) = event.session_id.as_deref() {
                self.backlog.remove_session(session);
            }
        }
        if persistence == EventPersistence::Persisted || !self.event_service.persistent() {
            self.backlog.push(event.clone());
            self.committed_sequence.store(sequence, Ordering::Release);
        }
        // broadcast Lagged 丢失靠断线重连回放补回，发送失败（无订阅者）忽略。
        if let Some(sender) = read_lock(&self.broadcast_tx).as_ref() {
            let _ = sender.send(event.clone());
        }
        drop(_append_guard);
        let listeners = read_lock(&self.listeners).clone();
        for listener in listeners {
            if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| listener(&event))).is_err()
            {
                tracing::warn!(target: "codeagent_sse_event_bus", "event_listener_panicked");
            }
        }
        Ok(EventAppendReceipt { event, persistence })
    }

    /// 流式增量走 per-session 定向通道（惰性创建）。
    fn push_streaming(&self, event: &ServerEvent) {
        let Some(session_id) = event.session_id.as_deref() else {
            // 无会话的流式增量没有定向目标，直接丢弃（瞬态，靠最终态兜底）。
            return;
        };
        let channel = read_lock(&self.streaming_channels).get(session_id).cloned();
        let Some(channel) = channel else {
            return;
        };
        // lagging 订阅者丢失增量是预期行为，不回放、不计数。
        let _ = channel.send(event.clone());
    }

    /// 执行事件自带的回放策略；`CheckPending` 时咨询已注册闸门。
    fn replay_allowed(&self, event: &ServerEvent) -> bool {
        match event.replay_strategy {
            ReplayStrategy::Always => true,
            ReplayStrategy::Never => false,
            // 宁可跳过不误弹：无闸门确认时不回放，重启场景靠 epoch + 快照对齐兜底。
            ReplayStrategy::CheckPending => {
                let gates = read_lock(&self.gates).clone();
                gates.iter().any(|gate| {
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        gate.should_replay(event)
                    }))
                    .unwrap_or_else(|_| {
                        tracing::warn!(target: "codeagent_sse_event_bus", "replay_gate_panicked");
                        false
                    })
                })
            }
        }
    }

    /// 回放决策：跳过实例销毁（防重连死循环）与传输层事件，再执行回放策略。
    fn replay_decision(&self, event: &ServerEvent) -> bool {
        if transform::is_replay_skipped(&event.event_type)
            || transform::is_transport_event(&event.event_type)
        {
            return false;
        }
        self.replay_allowed(event)
    }

    /// 回放截断时的原因：积压区为空通常是服务重启后内存清零。
    fn truncation_reason(&self) -> TruncationReason {
        if self.backlog.total() == 0 {
            TruncationReason::ServerRestarted
        } else {
            TruncationReason::BacklogTruncated
        }
    }
}

/// 锁中毒时恢复数据继续服务：积压区与订阅表是缓存，不是权威数据。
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
    fn replay_sources(&self) -> (u64, u64) {
        (
            self.cache_replays.load(Ordering::Relaxed),
            self.storage_replays.load(Ordering::Relaxed),
        )
    }
    fn maintain(&self) {
        if let Some(_activity) = self.activity.admit() {
            if self.is_retired() {
                return;
            }
            self.event_service.maintain();
            self.persistence_tx
                .send_replace(self.event_service.degraded());
        }
    }
    fn buffer_sizes(&self) -> (usize, usize) {
        (
            self.backlog.total(),
            read_lock(&self.streaming_channels).len(),
        )
    }
    fn append(&self, input: EventAppendInput) -> Result<EventAppendReceipt, EventAppendError> {
        self.append_event(input)
    }

    fn persistence_updates(&self) -> tokio::sync::watch::Receiver<bool> {
        self.persistence_tx.subscribe()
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

    fn replay_all(&self, after: Option<&str>) -> Result<Vec<ServerEvent>, ReplayTruncated> {
        let Some(last_event_id) = after else {
            // 首次连接无游标：不回放，客户端以 REST 快照对齐后续接实时流。
            return Ok(Vec::new());
        };
        if self.event_service.degraded() {
            return Err(ReplayTruncated {
                reason: TruncationReason::PersistenceDegraded,
                last_event_id: last_event_id.to_owned(),
                current_event_id: self.current_event_id(),
            });
        }
        let Some((epoch, cursor)) = parse_event_cursor(last_event_id) else {
            return Err(ReplayTruncated {
                reason: self.truncation_reason(),
                last_event_id: last_event_id.to_owned(),
                current_event_id: self.current_event_id(),
            });
        };
        if epoch != self.current_epoch() {
            return Err(ReplayTruncated {
                reason: TruncationReason::ServerRestarted,
                last_event_id: last_event_id.to_owned(),
                current_event_id: self.current_event_id(),
            });
        }
        if cursor > self.committed_sequence.load(Ordering::Acquire) {
            return Err(ReplayTruncated {
                reason: self.truncation_reason(),
                last_event_id: last_event_id.to_owned(),
                current_event_id: self.current_event_id(),
            });
        }
        match self.backlog.replay_after(cursor) {
            Ok(events) => {
                self.cache_replays.fetch_add(1, Ordering::Relaxed);
                Ok(events)
            }
            Err(_) => {
                self.storage_replays.fetch_add(1, Ordering::Relaxed);
                let outcome = self.event_service.replay_all(Some(cursor));
                if outcome.truncated {
                    Err(ReplayTruncated {
                        reason: self.truncation_reason(),
                        last_event_id: last_event_id.to_owned(),
                        current_event_id: self.current_event_id(),
                    })
                } else {
                    Ok(outcome.events)
                }
            }
        }
    }

    fn replay_session(
        &self,
        session_id: &str,
        after: Option<&str>,
    ) -> Result<Vec<ServerEvent>, ReplayTruncated> {
        let Some(last_event_id) = after else {
            return Ok(Vec::new());
        };
        if self.event_service.degraded() {
            return Err(ReplayTruncated {
                reason: TruncationReason::PersistenceDegraded,
                last_event_id: last_event_id.to_owned(),
                current_event_id: self.current_event_id(),
            });
        }
        let Some((epoch, cursor)) = parse_event_cursor(last_event_id) else {
            return Err(ReplayTruncated {
                reason: self.truncation_reason(),
                last_event_id: last_event_id.to_owned(),
                current_event_id: self.current_event_id(),
            });
        };
        if epoch != self.current_epoch() {
            return Err(ReplayTruncated {
                reason: TruncationReason::ServerRestarted,
                last_event_id: last_event_id.to_owned(),
                current_event_id: self.current_event_id(),
            });
        }
        if cursor > self.committed_sequence.load(Ordering::Acquire) {
            return Err(ReplayTruncated {
                reason: self.truncation_reason(),
                last_event_id: last_event_id.to_owned(),
                current_event_id: self.current_event_id(),
            });
        }
        match self.backlog.replay_session_after(session_id, cursor) {
            Ok(events) => {
                self.cache_replays.fetch_add(1, Ordering::Relaxed);
                Ok(events)
            }
            Err(_) => {
                self.storage_replays.fetch_add(1, Ordering::Relaxed);
                let outcome = self.event_service.replay_session(session_id, Some(cursor));
                if outcome.truncated {
                    Err(ReplayTruncated {
                        reason: self.truncation_reason(),
                        last_event_id: last_event_id.to_owned(),
                        current_event_id: self.current_event_id(),
                    })
                } else {
                    Ok(outcome.events)
                }
            }
        }
    }

    fn epoch(&self) -> String {
        self.current_epoch().to_owned()
    }

    fn current_event_id(&self) -> String {
        self.current_event_id()
    }

    fn should_replay(&self, event: &ServerEvent) -> bool {
        let Some(_activity) = self.activity.admit() else {
            return false;
        };
        !self.is_retired() && self.replay_decision(event)
    }

    fn register_replay_gate(&self, gate: Arc<dyn ReplayGate>) {
        let mut gates = write_lock(&self.gates);
        if !self.is_retired() {
            gates.push(gate);
        }
    }

    fn register_scoped_replay_gate(&self, gate: Arc<dyn ReplayGate>) -> EventRegistration {
        let mut gates = write_lock(&self.gates);
        if !self.is_retired() {
            gates.push(gate.clone());
        }
        registration(&self.gates, &gate)
    }
}
