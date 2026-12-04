//! SSE 总线的运行状态、快照队列与生命周期。

use core_contracts::sse_event::{
    EventAppendError, EventAppendInput, EventAppendReceipt, EventRegistration,
    SseEventBusObservation, ServerEvent, SessionRoutingContext,
};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use tokio::sync::broadcast;

fn source_error(error: String) -> EventAppendError {
    if error == "session_recovery_required" {
        EventAppendError::RecoveryRequired
    } else {
        EventAppendError::Unavailable
    }
}

/// 映射丢弃原因（观测计数用）。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MappingDrop {
    /// 限速超限丢弃。
    RateLimited,
    /// 投影返回 None 过滤。
    Filtered,
    /// 上下文缺失（session 无法解析路由）。
    InvalidContext,
    /// 监听回调 panic。
    Panicked,
}

#[derive(Default)]
struct Counters {
    active: AtomicU64,
    notifications: AtomicU64,
    rate_limited: AtomicU64,
    filtered: AtomicU64,
    invalid_context: AtomicU64,
    panicked: AtomicU64,
    lagged: AtomicU64,
}

impl Counters {
    fn drop_kind(&self, drop: MappingDrop) {
        match drop {
            MappingDrop::RateLimited => &self.rate_limited,
            MappingDrop::Filtered => &self.filtered,
            MappingDrop::InvalidContext => &self.invalid_context,
            MappingDrop::Panicked => &self.panicked,
        }
        .fetch_add(1, Ordering::Relaxed);
    }
}

/// SSE 事件总线后端契约。
pub trait SseEventBusBackend: Send + Sync + 'static {
    /// token 定向通道数（观测用）。
    fn streaming_channels_count(&self) -> usize;
    /// 追加事件并实时分发。流式增量事件走 per-session 定向通道，
    /// 不进广播；其余事件领号后广播，恒瞬态（不持久化、不回放）。
    fn append(&self, input: EventAppendInput) -> Result<EventAppendReceipt, EventAppendError>;

    /// 所属总线代次是否已退役。
    fn is_retired(&self) -> bool;

    /// 观察总线退役信号；退役后新订阅者立即读到 true。
    fn retirement(&self) -> tokio::sync::watch::Receiver<bool>;

    /// 订阅非流式事件的全局广播（恢复时先订阅再拉快照，先开窗）。
    fn subscribe(&self) -> broadcast::Receiver<ServerEvent>;

    /// 订阅指定会话的流式增量定向通道（惰性创建）。
    fn subscribe_streaming(&self, session_id: &str) -> broadcast::Receiver<ServerEvent>;

    /// 退订定向通道；通道无订阅者时移除。
    fn unsubscribe_streaming(&self, session_id: &str);

    /// 当前服务纪元。客户端比对 `server.connected.epoch` 判断服务是否换实例。
    fn epoch(&self) -> String;

    /// 当前最新事件 ID（快照参考截点与诊断用）。
    fn current_event_id(&self) -> String;
}

/// SSE 事件总线的类型化 Service 句柄。
#[derive(Clone)]
pub struct SseEventBusService(
    Arc<dyn SseEventBusBackend>,
    Arc<tokio::sync::Semaphore>,
    Option<Arc<dyn core_contracts::sse_event::SseEventSource>>,
    Arc<Counters>,
);

impl SseEventBusService {
    /// 包装一个后端实现。
    pub fn new(backend: Arc<dyn SseEventBusBackend>) -> Self {
        Self(
            backend,
            Arc::new(tokio::sync::Semaphore::new(128)),
            None,
            Arc::default(),
        )
    }

    /// 读取无业务标签的运行观测。
    pub fn observation(&self) -> SseEventBusObservation {
        SseEventBusObservation {
            active_streams: self.3.active.load(Ordering::Relaxed),
            queued_operations: 128usize.saturating_sub(self.1.available_permits()),
            streaming_channels: self.0.streaming_channels_count(),
            notifications: self.3.notifications.load(Ordering::Relaxed),
            mapping_dropped_rate_limited: self.3.rate_limited.load(Ordering::Relaxed),
            mapping_dropped_filtered: self.3.filtered.load(Ordering::Relaxed),
            mapping_dropped_invalid_context: self.3.invalid_context.load(Ordering::Relaxed),
            mapping_dropped_panicked: self.3.panicked.load(Ordering::Relaxed),
            lagged_receivers: self.3.lagged.load(Ordering::Relaxed),
        }
    }

    /// 连接观察租约随响应流释放。
    pub fn stream_registration(&self) -> EventRegistration {
        self.3.active.fetch_add(1, Ordering::Relaxed);
        let counters = self.3.clone();
        EventRegistration::new(move || {
            counters.active.fetch_sub(1, Ordering::Relaxed);
        })
    }

    /// 记录有界广播缓冲落后（客户端将收到 `server.stream_reset`）。
    pub fn note_lag(&self) {
        self.3.lagged.fetch_add(1, Ordering::Relaxed);
    }

    /// 记录映射丢弃（限速/过滤/上下文缺失/panic）。
    pub fn note_mapping_drop(&self, drop: MappingDrop) {
        self.3.drop_kind(drop);
    }

    /// 注入业务快照与路由端口；总线不依赖具体业务存储。
    pub fn with_source(
        mut self,
        source: Arc<dyn core_contracts::sse_event::SseEventSource>,
    ) -> Self {
        self.2 = Some(source);
        self
    }

    /// 解析会话的路由上下文（owner 与 directory）。
    pub async fn routing_async(
        &self,
        session: String,
    ) -> Result<Option<SessionRoutingContext>, EventAppendError> {
        let source = self.2.clone().ok_or(EventAppendError::Unavailable)?;
        let queue = self
            .1
            .clone()
            .try_acquire_owned()
            .map_err(|_| EventAppendError::Busy)?;
        tokio::task::spawn_blocking(move || {
            let _queue = queue;
            source.session_routing(&session)
        })
        .await
        .map_err(|_| EventAppendError::Unavailable)?
        .map_err(source_error)
    }

    /// 在线程池校验业务范围，禁止传输层自行猜测资源归属。
    pub async fn allows_scope_async(
        &self,
        owner: String,
        directory: Option<String>,
        session: Option<String>,
    ) -> Result<bool, EventAppendError> {
        let source = self.2.clone().ok_or(EventAppendError::Unavailable)?;
        let queue = self
            .1
            .clone()
            .try_acquire_owned()
            .map_err(|_| EventAppendError::Busy)?;
        tokio::task::spawn_blocking(move || {
            let _queue = queue;
            source.allows_scope(&owner, directory.as_deref(), session.as_deref())
        })
        .await
        .map_err(|_| EventAppendError::Unavailable)?
        .map_err(source_error)
    }

    /// 权威快照：状态由来源同一只读事务读出，epoch 与参考截点由总线组合。
    /// 客户端按"先订阅→拉快照→幂等套用→续实时"使用。
    pub async fn snapshot_async(
        &self,
        owner: String,
        directory: Option<String>,
        session: Option<String>,
    ) -> Result<serde_json::Value, EventAppendError> {
        let source = self.2.clone().ok_or(EventAppendError::Unavailable)?;
        let queue = self
            .1
            .clone()
            .try_acquire_owned()
            .map_err(|_| EventAppendError::Busy)?;
        let state = tokio::task::spawn_blocking(move || {
            let _queue = queue;
            source.snapshot(&owner, directory.as_deref(), session.as_deref())
        })
        .await
        .map_err(|_| EventAppendError::Unavailable)?
        .map_err(source_error)?;
        if self.is_retired() {
            return Err(EventAppendError::Retired);
        }
        Ok(serde_json::json!({
            "epoch": self.epoch(),
            "last_event_id": self.current_event_id(),
            "state": state,
        }))
    }

    /// 追加事件并实时分发；非流式事件计入通知观测。
    pub fn append(&self, input: EventAppendInput) -> Result<EventAppendReceipt, EventAppendError> {
        let receipt = self.0.append(input)?;
        if !core_contracts::sse_event::is_streaming_event_type(&receipt.event.event_type) {
            self.3.notifications.fetch_add(1, Ordering::Relaxed);
        }
        Ok(receipt)
    }

    /// 所属总线代次是否已退役。
    pub fn is_retired(&self) -> bool {
        self.0.is_retired()
    }

    /// 观察所属总线代次的退役信号。
    pub fn retirement(&self) -> tokio::sync::watch::Receiver<bool> {
        self.0.retirement()
    }

    /// 订阅非流式事件的全局广播。
    pub fn subscribe(&self) -> broadcast::Receiver<ServerEvent> {
        self.0.subscribe()
    }

    /// 订阅指定会话的流式增量定向通道。
    pub fn subscribe_streaming(&self, session_id: &str) -> broadcast::Receiver<ServerEvent> {
        self.0.subscribe_streaming(session_id)
    }

    /// 退订定向通道。
    pub fn unsubscribe_streaming(&self, session_id: &str) {
        self.0.unsubscribe_streaming(session_id)
    }

    /// 当前服务纪元。
    pub fn epoch(&self) -> String {
        self.0.epoch()
    }

    /// 当前最新事件 ID。
    pub fn current_event_id(&self) -> String {
        self.0.current_event_id()
    }
}

impl cordis_plugin_sdk::Service for SseEventBusService {
    const NAME: &'static str = "codeagent.sse_event_bus";
}
