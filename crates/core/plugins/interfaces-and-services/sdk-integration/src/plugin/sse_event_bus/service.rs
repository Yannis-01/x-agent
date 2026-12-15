use super::{EventVisibility, PublicEventCatalog};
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

#[derive(Default)]
struct Counters {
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
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<(), EventAppendError>> + Send>,
    >;
    /// 生成一个带总线代次身份的发布键和当前时间。
    fn next_publication_key(&self) -> Result<(String, i64), EventAppendError>;
    fn write_queue_stats(&self) -> super::write_queue::WriteQueueStats;
    fn is_retired(&self) -> bool;
    fn retirement(&self) -> tokio::sync::watch::Receiver<bool>;
    fn subscribe(&self) -> broadcast::Receiver<ServerEvent>;
    fn epoch(&self) -> String;
    fn current_event_id(&self) -> String;
}

#[derive(Clone)]
pub struct SseEventBusService {
    output: Option<super::OutputConverter>,
    catalog: PublicEventCatalog,
    backend: Arc<dyn SseEventBusBackend>,
    counters: Arc<Counters>,
}

impl SseEventBusService {
    pub fn new(backend: Arc<dyn SseEventBusBackend>) -> Self {
        Self {
            output: None,
            catalog: PublicEventCatalog::default(),
            backend,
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
                (active < 256).then_some(active + 1)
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
        let receipt = self.backend.append(input)?;
        self.counters.notifications.fetch_add(1, Ordering::Relaxed);
        Ok(receipt)
    }
    pub async fn append_async(
        &self,
        input: EventAppendInput,
    ) -> Result<EventAppendReceipt, EventAppendError> {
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
        receiver.await.map_err(|_| EventAppendError::Unavailable)?
    }
    pub fn accept_sync(
        &self,
        workspace: Option<String>,
        key: String,
        issued_at: i64,
        input: EventAppendInput,
    ) -> Result<EventAppendReceipt, EventAppendError> {
        self.catalog.validate(workspace.as_deref(), &input)?;
        let receipt = self
            .backend
            .append_publication(workspace, key, issued_at, input)?;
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
