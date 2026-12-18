use super::{AcceptedProgress, EventVisibility, PublicEventCatalog};
use agent_event_journal::{BatchAppend, EventJournal};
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
        self.append_with_observer(workspace, key, issued_at, input, None)
    }
    fn append_with_observer(
        &self,
        workspace: Option<String>,
        key: String,
        issued_at: i64,
        input: EventAppendInput,
        on_commit: Option<super::write_queue::CommitObserver>,
    ) -> Result<EventAppendReceipt, EventAppendError>;
    /// 排进统一写入队列：容量已满时阻塞等待（背压）；`reply` 为空表示不等结果。
    fn enqueue_publication(
        &self,
        request: BatchAppend,
        reply: Option<super::write_queue::ReplySink>,
    ) -> Result<(), EventAppendError>;
    /// 异步版入队：满了转到阻塞线程池等待容量。
    fn enqueue_publication_async(
        &self,
        request: BatchAppend,
        reply: Option<super::write_queue::ReplySink>,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), EventAppendError>> + Send>>;
    /// 生成一个带总线代次身份的发布键和当前时间。
    fn next_publication_key(&self) -> Result<(String, i64), EventAppendError>;
    fn write_queue_stats(&self) -> super::write_queue::WriteQueueStats;
    fn is_retired(&self) -> bool;
    fn retirement(&self) -> tokio::sync::watch::Receiver<bool>;
    fn subscribe(&self) -> broadcast::Receiver<ServerEvent>;
    fn epoch(&self) -> String;
    fn current_event_id(&self) -> String;
}

type ProgressHandler = Arc<dyn Fn(AcceptedProgress<'_>) + Send + Sync>;

/// 重建进度的提交回调：与显式进度共用同一包装。
fn reconstructed_observer(
    reconstructed: &super::ingress::ReconstructedProgress,
    record: ProgressHandler,
) -> super::write_queue::CommitObserver {
    use super::ingress::ReconstructedProgress;
    match reconstructed {
        ReconstructedProgress::Chunk(chunk) => {
            progress_observer(AcceptedProgress::Chunk(chunk), record)
        }
        ReconstructedProgress::Block(block) => {
            progress_observer(AcceptedProgress::Block(block), record)
        }
        ReconstructedProgress::ToolCompleted(tool) => {
            progress_observer(AcceptedProgress::ToolCompleted(tool), record)
        }
        ReconstructedProgress::ToolProgress(progress) => {
            progress_observer(AcceptedProgress::ToolProgress(progress), record)
        }
    }
}

// 写入在独立线程提交，只有已绑定进度处理器的事件才需要持有领域载荷。
fn progress_observer(
    event: AcceptedProgress<'_>,
    record: ProgressHandler,
) -> super::write_queue::CommitObserver {
    match event {
        AcceptedProgress::Chunk(chunk) => {
            let chunk = (*chunk).clone();
            Box::new(move || record(AcceptedProgress::Chunk(&chunk)))
        }
        AcceptedProgress::Block(block) => {
            let block = (*block).clone();
            Box::new(move || record(AcceptedProgress::Block(&block)))
        }
        AcceptedProgress::ToolCompleted(tool) => {
            let tool = (*tool).clone();
            Box::new(move || record(AcceptedProgress::ToolCompleted(&tool)))
        }
        AcceptedProgress::ToolProgress(progress) => {
            let progress = (*progress).clone();
            Box::new(move || record(AcceptedProgress::ToolProgress(&progress)))
        }
    }
}

type ArtifactHandler = Box<dyn Fn(&str, &str, &mut serde_json::Value, StreamLimits) + Send + Sync>;

#[derive(Clone)]
pub struct SseEventBusService {
    output: Option<super::OutputConverter>,
    catalog: PublicEventCatalog,
    backend: Arc<dyn SseEventBusBackend>,
    artifacts: Arc<std::sync::OnceLock<ArtifactHandler>>,
    progress: Arc<std::sync::OnceLock<ProgressHandler>>,
    counters: Arc<Counters>,
    previews: broadcast::Sender<(u64, Arc<core_contracts::sse_event::PublicEventEnvelope>)>,
}

impl SseEventBusService {
    pub fn new(backend: Arc<dyn SseEventBusBackend>) -> Self {
        Self {
            output: None,
            catalog: PublicEventCatalog::default(),
            backend,
            artifacts: Arc::default(),
            progress: Arc::default(),
            counters: Arc::default(),
            previews: broadcast::channel(256).0,
        }
    }

    /// Bounded live text and fixed progress indicators only. Never append previews or advance the replay cursor.
    pub fn preview_text(&self, event: core_contracts::sse_event::PublicEventEnvelope) {
        let allowed = match event.r#type.as_str() {
            "message.updated" | "message.part.delta" => true,
            "message.part.updated" => {
                let part = &event.properties["part"];
                part["type"] == "reasoning"
                    && part["sessionID"].as_str() == event.session_id.as_deref()
                    && matches!(
                        part["text"].as_str(),
                        Some("Waiting for model…" | "Thinking…" | "Preparing tool calls…")
                    )
            }
            _ => false,
        };
        if self.previews.receiver_count() == 0
            || self.is_retired()
            || !allowed
            || event.session_id.as_deref().is_none_or(str::is_empty)
            || event.workspace.as_deref().is_none_or(str::is_empty)
            || event.visibility != core_contracts::sse_event::EnvelopeVisibility::Public
        {
            return;
        }
        let _ = self
            .previews
            .send((self.journal().position(), Arc::new(event)));
    }

    pub(super) fn subscribe_previews(
        &self,
    ) -> broadcast::Receiver<(u64, Arc<core_contracts::sse_event::PublicEventEnvelope>)> {
        self.previews.subscribe()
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
            // 统一写入队列的真实排队深度；正在提交的批次不占队列。
            queued_operations: self.backend.write_queue_stats().queued,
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
        self.progress.set(Arc::new(handler)).is_ok()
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

    /// 写入队列的观测快照：排队深度、在途容量、提交条数、批次数与背压等待。
    pub fn write_queue_stats(&self) -> super::write_queue::WriteQueueStats {
        self.backend.write_queue_stats()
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
        self.catalog.validate(None, &input)?;
        let input = self.prepare(input);
        let (publication_key, issued_at) = self.backend.next_publication_key()?;
        let (sender, receiver) = tokio::sync::oneshot::channel();
        let reply: super::write_queue::ReplySink = Box::new(move |result| {
            let _ = sender.send(result);
        });
        // 队列满了转阻塞池等待容量（背压），不占异步工作线程。
        self.backend
            .enqueue_publication_async(
                BatchAppend {
                    workspace: None,
                    publication_key,
                    issued_at,
                    input,
                },
                Some(reply),
            )
            .await?;
        let receipt = receiver
            .await
            .map_err(|_| EventAppendError::Unavailable)??;
        self.counters.notifications.fetch_add(1, Ordering::Relaxed);
        Ok(receipt)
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
        self.catalog.validate(workspace.as_deref(), &input)?;
        let input = self.prepare(input);
        let receipt = match (progress, self.progress.get()) {
            (Some(event), Some(record)) => self.backend.append_with_observer(
                workspace,
                key,
                issued_at,
                input,
                Some(progress_observer(event, record.clone())),
            )?,
            // 信封路径（注册器发布）不带进程内进度：按事件名从落账载荷重建，实时预览不因迁移断链。
            (None, Some(record)) => match super::ingress::reconstruct_progress(&input) {
                Some(reconstructed) => {
                    let observer = reconstructed_observer(&reconstructed, record.clone());
                    self.backend.append_with_observer(
                        workspace,
                        key,
                        issued_at,
                        input,
                        Some(observer),
                    )?
                }
                None => self.backend.append_publication(workspace, key, issued_at, input)?,
            },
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

#[cfg(test)]
#[path = "../../../tests/unit/plugin/sse_event_bus/service.rs"]
mod tests;
