use super::{AcceptedProgress, EventVisibility, PublicEventCatalog};
use agent_event_journal::EventJournal;
use core_contracts::sse_event::{
    EventAppendError, EventAppendInput, EventAppendReceipt, EventRegistration, ServerEvent,
    SseEventBusObservation,
};
use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};
use tokio::sync::broadcast;

#[derive(Clone, Copy, Debug, serde::Deserialize)]
#[serde(default)]
pub struct StreamLimits {
    pub connection_limit: u64,
    pub pending_frames: usize,
    pub pending_bytes: u64,
    pub global_pending_bytes: u64,
    pub max_frame_bytes: usize,
    pub artifact_inline_threshold_bytes: usize,
    pub heartbeat_seconds: u64,
}

impl Default for StreamLimits {
    fn default() -> Self {
        Self {
            connection_limit: 64,
            pending_frames: 256,
            pending_bytes: 1 << 20,
            global_pending_bytes: 16 << 20,
            max_frame_bytes: 256 << 10,
            artifact_inline_threshold_bytes: 32 << 10,
            heartbeat_seconds: 15,
        }
    }
}

impl StreamLimits {
    pub(super) fn page_bytes(self) -> u64 {
        self.pending_bytes
            .min(self.global_pending_bytes / self.connection_limit)
    }
}

#[derive(Default)]
struct Counters {
    limits: std::sync::RwLock<StreamLimits>,
    active: AtomicU64,
    notifications: AtomicU64,
    lagged: AtomicU64,
}

pub trait SseEventBusBackend: Send + Sync + 'static {
    fn journal(&self) -> Arc<EventJournal>;
    fn append(&self, input: EventAppendInput) -> Result<EventAppendReceipt, EventAppendError>;
    fn append_publication(
        &self,
        workspace: Option<String>,
        key: String,
        issued_at: i64,
        input: EventAppendInput,
    ) -> Result<EventAppendReceipt, EventAppendError> {
        self.append_with_observer(workspace, key, issued_at, input, &|| {})
    }
    fn append_with_observer(
        &self,
        workspace: Option<String>,
        key: String,
        issued_at: i64,
        input: EventAppendInput,
        on_append: &dyn Fn(),
    ) -> Result<EventAppendReceipt, EventAppendError>;
    fn is_retired(&self) -> bool;
    fn retirement(&self) -> tokio::sync::watch::Receiver<bool>;
    fn subscribe(&self) -> broadcast::Receiver<ServerEvent>;
    fn epoch(&self) -> String;
    fn current_event_id(&self) -> String;
}

type ProgressHandler = Box<dyn Fn(AcceptedProgress<'_>) + Send + Sync>;
type ArtifactHandler = Box<dyn Fn(&str, &str, &mut serde_json::Value, StreamLimits) + Send + Sync>;

#[derive(Clone)]
pub struct SseEventBusService {
    output: Option<super::OutputConverter>,
    catalog: PublicEventCatalog,
    backend: Arc<dyn SseEventBusBackend>,
    queue: Arc<tokio::sync::Semaphore>,
    artifacts: Arc<std::sync::OnceLock<ArtifactHandler>>,
    progress: Arc<std::sync::OnceLock<ProgressHandler>>,
    counters: Arc<Counters>,
}

/// 总线自身的异步写入通道。`append_async` 的调用方按调用顺序进入这里，
/// 由一个阻塞线程依次写入，避免每次发布各自 `spawn_blocking` 时后发先至。
static ASYNC_WRITE_SENDER: std::sync::OnceLock<
    std::sync::mpsc::SyncSender<Box<dyn FnOnce() + Send>>,
> = std::sync::OnceLock::new();

/// 与 [`SseEventBusService::new`] 中的并发上限保持一致。
const ASYNC_WRITE_QUEUE_CAPACITY: usize = 1024;

fn enqueue_async_write(write: impl FnOnce() + Send + 'static) -> Result<(), EventAppendError> {
    let sender = ASYNC_WRITE_SENDER.get_or_init(|| {
        let (sender, receiver) =
            std::sync::mpsc::sync_channel::<Box<dyn FnOnce() + Send>>(ASYNC_WRITE_QUEUE_CAPACITY);
        std::thread::Builder::new()
            .name("sse-bus-async-writer".into())
            .spawn(move || {
                for write in receiver {
                    write();
                }
            })
            .expect("spawn sse bus async writer");
        sender
    });
    sender
        .try_send(Box::new(write))
        .map_err(|error| match error {
            std::sync::mpsc::TrySendError::Full(_) => EventAppendError::Busy,
            std::sync::mpsc::TrySendError::Disconnected(_) => EventAppendError::Unavailable,
        })
}

impl SseEventBusService {
    pub fn new(backend: Arc<dyn SseEventBusBackend>) -> Self {
        Self {
            output: None,
            catalog: PublicEventCatalog::default(),
            backend,
            queue: Arc::new(tokio::sync::Semaphore::new(128)),
            artifacts: Arc::default(),
            progress: Arc::default(),
            counters: Arc::default(),
        }
    }

    pub fn with_catalog(mut self, catalog: PublicEventCatalog) -> Self {
        self.catalog = catalog;
        self
    }

    /// 晚于总线挂载的领域插件在激活时补登记公开事件名。
    pub fn register_catalog(
        &self,
        event_type: impl Into<String>,
        visibility: EventVisibility,
    ) -> Result<(), EventAppendError> {
        self.catalog.register(event_type, visibility)
    }

    pub fn with_output(mut self, output: Option<super::OutputConverter>) -> Self {
        self.output = output;
        self
    }

    pub(crate) fn convert_output(
        &self,
        frame: &sdk_integration_contracts::services::sse_output::SseOutputFrame,
    ) -> Result<
        sdk_integration_contracts::services::sse_output::SseWireFrame,
        sdk_integration_contracts::services::sse_output::SseOutputError,
    > {
        match &self.output {
            Some(output) => output(frame),
            None => Ok(super::encode::standard(frame)),
        }
    }
    pub fn journal(&self) -> Arc<EventJournal> {
        self.backend.journal()
    }

    pub fn observation(&self) -> SseEventBusObservation {
        SseEventBusObservation {
            active_streams: self.counters.active.load(Ordering::Relaxed),
            queued_operations: 128usize.saturating_sub(self.queue.available_permits()),
            streaming_channels: 0,
            notifications: self.counters.notifications.load(Ordering::Relaxed),
            mapping_dropped_rate_limited: 0,
            mapping_dropped_filtered: 0,
            mapping_dropped_invalid_context: 0,
            mapping_dropped_panicked: 0,
            lagged_receivers: self.counters.lagged.load(Ordering::Relaxed),
        }
    }
    /// 应用在启动时绑定会话媒体存储，日志与实时订阅使用同一个投影。
    pub fn bind_artifacts(
        &self,
        handler: impl Fn(&str, &str, &mut serde_json::Value, StreamLimits) + Send + Sync + 'static,
    ) -> bool {
        self.artifacts.set(Box::new(handler)).is_ok()
    }

    /// 在新记录广播前同步更新内存预览。回调不得阻塞或重新进入总线。
    pub fn bind_progress(
        &self,
        handler: impl Fn(AcceptedProgress<'_>) + Send + Sync + 'static,
    ) -> bool {
        self.progress.set(Box::new(handler)).is_ok()
    }

    fn prepare(&self, mut input: EventAppendInput) -> EventAppendInput {
        if let (Some(handler), Some(session)) = (self.artifacts.get(), input.session_id.as_deref())
        {
            handler(
                session,
                &input.event_type,
                &mut input.payload,
                self.limits(),
            );
            if let Some(envelope) = &mut input.envelope {
                envelope.properties.clone_from(&input.payload);
            }
        }
        input
    }

    pub fn set_stream_limits(&self, mut limits: StreamLimits) {
        limits.connection_limit = limits.connection_limit.clamp(1, 4096);
        limits.pending_frames = limits.pending_frames.clamp(1, 4096);
        limits.pending_bytes = limits.pending_bytes.clamp(64 << 10, 16 << 20);
        limits.global_pending_bytes = limits.global_pending_bytes.clamp(1 << 20, 256 << 20);
        limits.max_frame_bytes = limits.max_frame_bytes.clamp(4 << 10, 1 << 20);
        // 每个获准连接至少能读取一个合法帧，预算不足时拒绝新连接。
        limits.max_frame_bytes = limits.max_frame_bytes.min(limits.pending_bytes as usize);
        limits.connection_limit = limits
            .connection_limit
            .min(limits.global_pending_bytes / limits.max_frame_bytes as u64);
        limits.artifact_inline_threshold_bytes =
            limits.artifact_inline_threshold_bytes.clamp(4096, 65536);
        limits.heartbeat_seconds = limits.heartbeat_seconds.clamp(5, 60);
        *self
            .counters
            .limits
            .write()
            .unwrap_or_else(|e| e.into_inner()) = limits;
    }

    pub(super) fn limits(&self) -> StreamLimits {
        *self
            .counters
            .limits
            .read()
            .unwrap_or_else(|e| e.into_inner())
    }

    pub fn stream_registration(&self) -> Result<EventRegistration, EventAppendError> {
        if self.is_retired() {
            return Err(EventAppendError::Retired);
        }
        self.counters
            .active
            .try_update(Ordering::AcqRel, Ordering::Acquire, |active| {
                (active < self.limits().connection_limit).then_some(active + 1)
            })
            .map_err(|_| EventAppendError::Busy)?;
        let counters = self.counters.clone();
        Ok(EventRegistration::new(move || {
            counters.active.fetch_sub(1, Ordering::Relaxed);
        }))
    }
    pub fn note_lag(&self) {
        self.counters.lagged.fetch_add(1, Ordering::Relaxed);
    }
    pub fn append(&self, input: EventAppendInput) -> Result<EventAppendReceipt, EventAppendError> {
        self.catalog.validate(None, &input)?;
        let receipt = self.backend.append(self.prepare(input))?;
        self.counters.notifications.fetch_add(1, Ordering::Relaxed);
        Ok(receipt)
    }
    pub async fn append_async(
        &self,
        input: EventAppendInput,
    ) -> Result<EventAppendReceipt, EventAppendError> {
        let permit = self
            .queue
            .clone()
            .try_acquire_owned()
            .map_err(|_| EventAppendError::Busy)?;
        let service = self.clone();
        let (written, receipt) = tokio::sync::oneshot::channel();
        enqueue_async_write(move || {
            let _permit = permit;
            let _ = written.send(service.append(input));
        })?;
        receipt.await.map_err(|_| EventAppendError::Unavailable)?
    }
    pub fn accept_sync(
        &self,
        workspace: Option<String>,
        key: String,
        issued_at: i64,
        input: EventAppendInput,
    ) -> Result<EventAppendReceipt, EventAppendError> {
        self.accept(workspace, key, issued_at, input, None)
    }
    pub(super) fn accept(
        &self,
        workspace: Option<String>,
        key: String,
        issued_at: i64,
        input: EventAppendInput,
        progress: Option<AcceptedProgress<'_>>,
    ) -> Result<EventAppendReceipt, EventAppendError> {
        let _permit = self
            .queue
            .try_acquire()
            .map_err(|_| EventAppendError::Busy)?;
        self.catalog.validate(workspace.as_deref(), &input)?;
        let input = self.prepare(input);
        let receipt = match (progress, self.progress.get()) {
            (Some(event), Some(record)) => {
                self.backend
                    .append_with_observer(workspace, key, issued_at, input, &|| record(event))?
            }
            _ => self
                .backend
                .append_publication(workspace, key, issued_at, input)?,
        };
        self.counters.notifications.fetch_add(1, Ordering::Relaxed);
        Ok(receipt)
    }
    pub fn is_retired(&self) -> bool {
        self.backend.is_retired()
    }
    pub fn retirement(&self) -> tokio::sync::watch::Receiver<bool> {
        self.backend.retirement()
    }
    pub fn subscribe(&self) -> broadcast::Receiver<ServerEvent> {
        self.backend.subscribe()
    }
    pub fn epoch(&self) -> String {
        self.backend.epoch()
    }
    pub fn current_event_id(&self) -> String {
        self.backend.current_event_id()
    }
}

impl cordis_plugin_sdk::Service for SseEventBusService {
    const NAME: &'static str = "codeagent.sse_event_bus";
}
