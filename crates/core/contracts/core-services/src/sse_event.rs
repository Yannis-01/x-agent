//! SSE 事件总线的进程内 Service 端口。
//!
//! 端口只描述能力：汇聚（append）、订阅（subscribe / 定向流式通道）、
//! 回放（replay）与纪元（epoch）。积压区、持久化与回放闸门都是实现细节，
//! 由 `codeagent-plugin-sdk-integration` 提供；业务插件经本端口消费，不依赖实现 crate。

use core_contracts::sse_event::{
    EventAppendError, EventAppendInput, EventAppendReceipt, EventRegistration, ReplayGate,
    ReplayTruncated, ServerEvent,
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

#[derive(Default)]
struct Counters {
    active: AtomicU64,
    persisted: AtomicU64,
    live_only: AtomicU64,
    replays: AtomicU64,
    truncations: AtomicU64,
    lagged: AtomicU64,
}

struct ReplayCancellation(Arc<std::sync::atomic::AtomicBool>);

impl Drop for ReplayCancellation {
    fn drop(&mut self) {
        self.0.store(true, std::sync::atomic::Ordering::Release);
    }
}

/// SSE 事件总线后端契约。
pub trait SseEventBusBackend: Send + Sync + 'static {
    /// 当前内存回放条数与定向通道数。
    fn buffer_sizes(&self) -> (usize, usize);
    fn replay_sources(&self) -> (u64, u64);
    /// 同步维护仅供工作线程调用。
    fn maintain(&self);
    /// 追加事件并实时分发。流式增量事件走 per-session 定向通道，
    /// 不进积压区、不持久化；其余事件写持久化 + 进积压区 + 广播。
    fn append(&self, input: EventAppendInput) -> Result<EventAppendReceipt, EventAppendError>;

    /// 观察存储降级状态，true 表示当前不可承诺持久恢复。
    fn persistence_updates(&self) -> tokio::sync::watch::Receiver<bool>;

    /// 所属总线代次是否已退役。
    fn is_retired(&self) -> bool;

    /// 观察总线退役信号；退役后新订阅者立即读到 true。
    fn retirement(&self) -> tokio::sync::watch::Receiver<bool>;

    /// 订阅非流式事件的全局广播（必须在 replay 之前调用，先开窗再回放）。
    fn subscribe(&self) -> broadcast::Receiver<ServerEvent>;

    /// 订阅指定会话的流式增量定向通道（惰性创建）。
    fn subscribe_streaming(&self, session_id: &str) -> broadcast::Receiver<ServerEvent>;

    /// 退订定向通道；通道无订阅者时移除。
    fn unsubscribe_streaming(&self, session_id: &str);

    /// 按全局游标回放（积压区优先、持久化兜底、都未命中返回截断）。
    fn replay_all(&self, after: Option<&str>) -> Result<Vec<ServerEvent>, ReplayTruncated>;

    /// 按会话回放指定会话在游标之后的事件。
    fn replay_session(
        &self,
        session_id: &str,
        after: Option<&str>,
    ) -> Result<Vec<ServerEvent>, ReplayTruncated>;

    /// 当前服务纪元。客户端比对 `server.connected.epoch` 判断服务是否换实例。
    fn epoch(&self) -> String;

    /// 当前最新事件 ID（截断通知的 current_event_id）。
    fn current_event_id(&self) -> String;

    /// 执行事件自带的回放策略（`CheckPending` 时咨询已注册的回放闸门）。
    fn should_replay(&self, event: &ServerEvent) -> bool;

    /// 注册回放闸门（权限、问题等域各自注册，查自己的挂起状态）。
    fn register_replay_gate(&self, gate: Arc<dyn ReplayGate>);
    /// 注册可独立撤销的业务域回放闸门。
    fn register_scoped_replay_gate(&self, gate: Arc<dyn ReplayGate>) -> EventRegistration;
}

/// SSE 事件总线的类型化 Service 句柄。
#[derive(Clone)]
pub struct SseEventBusService(
    Arc<dyn SseEventBusBackend>,
    Arc<tokio::sync::Semaphore>,
    Arc<tokio::sync::Mutex<()>>,
    Option<Arc<dyn core_contracts::sse_event::SseEventSource>>,
    Arc<Counters>,
);

impl SseEventBusService {
    /// 包装一个后端实现。
    pub fn new(backend: Arc<dyn SseEventBusBackend>) -> Self {
        Self(
            backend,
            Arc::new(tokio::sync::Semaphore::new(128)),
            Arc::new(tokio::sync::Mutex::new(())),
            None,
            Arc::default(),
        )
    }

    /// 读取无业务标签的运行观测。
    pub fn observation(&self) -> core_contracts::sse_event::SseEventBusObservation {
        let (backlog_events, streaming_channels) = self.0.buffer_sizes();
        let (cache_replays, storage_replays) = self.0.replay_sources();
        core_contracts::sse_event::SseEventBusObservation {
            active_streams: self.4.active.load(Ordering::Relaxed),
            queued_operations: 128usize.saturating_sub(self.1.available_permits()),
            backlog_events,
            streaming_channels,
            persisted_confirmations: self.4.persisted.load(Ordering::Relaxed),
            live_only_confirmations: self.4.live_only.load(Ordering::Relaxed),
            replay_requests: self.4.replays.load(Ordering::Relaxed),
            cache_replays,
            storage_replays,
            replay_truncations: self.4.truncations.load(Ordering::Relaxed),
            lagged_receivers: self.4.lagged.load(Ordering::Relaxed),
            persistence_degraded: *self.persistence_updates().borrow(),
        }
    }

    /// 连接观察租约随响应流释放。
    pub fn stream_registration(&self) -> EventRegistration {
        self.4.active.fetch_add(1, Ordering::Relaxed);
        let counters = self.4.clone();
        EventRegistration::new(move || {
            counters.active.fetch_sub(1, Ordering::Relaxed);
        })
    }

    /// 记录传输层回放重置信号。
    pub fn note_truncation(&self) {
        self.4.truncations.fetch_add(1, Ordering::Relaxed);
    }

    /// 记录有界广播缓冲落后。
    pub fn note_lag(&self) {
        self.4.lagged.fetch_add(1, Ordering::Relaxed);
    }

    fn confirm(&self, receipt: &EventAppendReceipt) {
        if core_contracts::sse_event::is_streaming_event_type(&receipt.event.event_type) {
            return;
        }
        match receipt.persistence {
            core_contracts::sse_event::EventPersistence::Persisted => {
                self.4.persisted.fetch_add(1, Ordering::Relaxed);
            }
            core_contracts::sse_event::EventPersistence::LiveOnly => {
                self.4.live_only.fetch_add(1, Ordering::Relaxed);
            }
        }
    }

    /// 注入业务快照与 outbox 端口；总线不依赖具体业务存储。
    pub fn with_source(
        mut self,
        source: Arc<dyn core_contracts::sse_event::SseEventSource>,
    ) -> Self {
        self.3 = Some(source);
        self
    }

    /// 周期清理与发布共用执行边界。
    pub async fn maintain_async(&self) -> Result<(), EventAppendError> {
        let queue = self
            .1
            .clone()
            .try_acquire_owned()
            .map_err(|_| EventAppendError::Busy)?;
        let serial = self.2.clone().lock_owned().await;
        let backend = self.0.clone();
        tokio::task::spawn_blocking(move || {
            let (_queue, _serial) = (queue, serial);
            backend.maintain();
        })
        .await
        .map_err(|_| EventAppendError::Unavailable)
    }

    /// 为实时生产者绑定业务源给出的目录。
    pub async fn directory_async(
        &self,
        owner: String,
        session: String,
    ) -> Result<Option<String>, EventAppendError> {
        let source = self.3.clone().ok_or(EventAppendError::Unavailable)?;
        let queue = self
            .1
            .clone()
            .try_acquire_owned()
            .map_err(|_| EventAppendError::Busy)?;
        tokio::task::spawn_blocking(move || {
            let _queue = queue;
            source.directory(&owner, &session)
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
        let source = self.3.clone().ok_or(EventAppendError::Unavailable)?;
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

    /// 获取具有提交屏障的权威状态；失败时不返回伪造游标。
    pub async fn snapshot_async(
        &self,
        owner: String,
        directory: Option<String>,
        session: Option<String>,
    ) -> Result<serde_json::Value, EventAppendError> {
        let source = self.3.clone().ok_or(EventAppendError::Unavailable)?;
        let queue = Arc::new(
            self.1
                .clone()
                .try_acquire_owned()
                .map_err(|_| EventAppendError::Busy)?,
        );
        let epoch = self.epoch();
        let read = source.clone();
        let reading = queue.clone();
        let snapshot = tokio::task::spawn_blocking(move || {
            let _queue = reading;
            read.snapshot(&owner, directory.as_deref(), session.as_deref())
        })
        .await
        .map_err(|_| EventAppendError::Unavailable)?
        .map_err(source_error)?;
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            if self.is_retired() || self.epoch() != epoch {
                return Err(EventAppendError::Retired);
            }
            if *self.persistence_updates().borrow() {
                return Err(EventAppendError::Unavailable);
            }
            let read = source.clone();
            let identity = epoch.clone();
            let high = snapshot.source_sequence;
            let checking = queue.clone();
            let cursor = tokio::task::spawn_blocking(move || {
                let _queue = checking;
                read.barrier(high, &identity)
            })
            .await
            .map_err(|_| EventAppendError::Unavailable)?
            .map_err(|_| EventAppendError::Unavailable)?;
            if let Some(cursor) = cursor {
                if self.is_retired() || *self.persistence_updates().borrow() {
                    return Err(EventAppendError::Unavailable);
                }
                return Ok(serde_json::json!({"epoch":epoch,"last_event_id":cursor,
                    "source_sequence":snapshot.source_sequence.to_string(),"state":snapshot.state}));
            }
            if tokio::time::Instant::now() >= deadline {
                return Err(EventAppendError::Unavailable);
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
    }

    /// 有界异步发布；同步存储只在 blocking 工作线程执行。
    pub async fn append_async(
        &self,
        input: EventAppendInput,
    ) -> Result<EventAppendReceipt, EventAppendError> {
        let queue = self
            .1
            .clone()
            .try_acquire_owned()
            .map_err(|_| EventAppendError::Busy)?;
        let serial = self.2.clone().lock_owned().await;
        let backend = self.0.clone();
        let publisher = self.clone();
        tokio::task::spawn_blocking(move || {
            let (_queue, _serial) = (queue, serial);
            let receipt = backend.append(input)?;
            publisher.confirm(&receipt);
            Ok(receipt)
        })
        .await
        .map_err(|_| EventAppendError::Unavailable)?
    }

    /// 在线程池执行持久化回放，与异步发布共享有界执行队列。
    pub async fn replay_async(
        &self,
        after: String,
    ) -> Result<Result<Vec<ServerEvent>, ReplayTruncated>, EventAppendError> {
        self.4.replays.fetch_add(1, Ordering::Relaxed);
        let queue = self
            .1
            .clone()
            .try_acquire_owned()
            .map_err(|_| EventAppendError::Busy)?;
        let serial = self.2.clone().lock_owned().await;
        let backend = self.0.clone();
        let cancelled = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let _cancellation = ReplayCancellation(cancelled.clone());
        tokio::task::spawn_blocking(move || {
            let (_queue, _serial) = (queue, serial);
            backend.replay_all(Some(&after)).map(|events| {
                events
                    .into_iter()
                    .take_while(|_| {
                        !cancelled.load(std::sync::atomic::Ordering::Acquire)
                            && !backend.is_retired()
                    })
                    .filter(|event| backend.should_replay(event))
                    .collect()
            })
        })
        .await
        .map_err(|_| EventAppendError::Unavailable)
    }

    /// 追加事件并实时分发。
    pub fn append(&self, input: EventAppendInput) -> Result<EventAppendReceipt, EventAppendError> {
        let receipt = self.0.append(input)?;
        self.confirm(&receipt);
        Ok(receipt)
    }

    /// 观察持久化是否降级。
    pub fn persistence_updates(&self) -> tokio::sync::watch::Receiver<bool> {
        self.0.persistence_updates()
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

    /// 按全局游标回放。
    pub fn replay_all(&self, after: Option<&str>) -> Result<Vec<ServerEvent>, ReplayTruncated> {
        self.0.replay_all(after)
    }

    /// 按会话回放。
    pub fn replay_session(
        &self,
        session_id: &str,
        after: Option<&str>,
    ) -> Result<Vec<ServerEvent>, ReplayTruncated> {
        self.0.replay_session(session_id, after)
    }

    /// 当前服务纪元。
    pub fn epoch(&self) -> String {
        self.0.epoch()
    }

    /// 当前最新事件 ID。
    pub fn current_event_id(&self) -> String {
        self.0.current_event_id()
    }

    /// 执行事件自带的回放策略。
    pub fn should_replay(&self, event: &ServerEvent) -> bool {
        self.0.should_replay(event)
    }

    /// 注册回放闸门。
    pub fn register_replay_gate(&self, gate: Arc<dyn ReplayGate>) {
        self.0.register_replay_gate(gate)
    }

    /// 注册业务域租约；业务域退役时释放句柄即可撤销。
    pub fn register_scoped_replay_gate(&self, gate: Arc<dyn ReplayGate>) -> EventRegistration {
        self.0.register_scoped_replay_gate(gate)
    }
}

impl cordis_rs::Service for SseEventBusService {
    const NAME: &'static str = "codeagent.sse_event_bus";
}
