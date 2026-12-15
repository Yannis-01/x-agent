use super::{epoch::EpochManager, service::SseEventBusBackend};
use agent_event_journal::{BatchAppend, EventJournal, JournalError};
use core_contracts::sse_event::{
    EventAppendError, EventAppendInput, EventAppendReceipt, EventRegistration, ServerEvent,
};
use std::sync::{
    Arc, RwLock,
    atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
};
use tokio::sync::broadcast;

pub const BROADCAST_CAPACITY: usize = 4096;

/// 事件监听器：进程内扩展钩子，事件发布后同步回调。
///
/// 监听器在写入线程上执行，不得发布新事件（会等待自己造成死锁）。
pub type EventListener = Box<dyn Fn(&ServerEvent) + Send + Sync>;

/// 接收侧统一写入队列的观测快照。
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct WriteQueueStats {
    /// 当前排队条数（不含正在提交的批次）。
    pub queued: usize,
    pub capacity: usize,
    /// 提交成功的累计条数（按事件计）。
    pub committed: u64,
    /// 提交批次的累计次数。
    pub batches: u64,
    /// 最近一个批次的条数。
    pub last_batch: usize,
}

/// 回执回传：同步等待或异步回调都经由它。
pub(crate) type ReplySink =
    Box<dyn FnOnce(Result<EventAppendReceipt, EventAppendError>) + Send>;

#[derive(Clone)]
pub struct EventBusOptions {
    pub journal: Option<Arc<EventJournal>>,
    /// 统一写入队列容量；满时发布得到 Busy。
    pub write_queue_capacity: usize,
    /// 单个提交批次的条数上限。
    pub write_batch_max_records: usize,
    /// 单个提交批次的字节上限（按载荷估算）。
    pub write_batch_max_bytes: usize,
}

impl Default for EventBusOptions {
    fn default() -> Self {
        Self {
            journal: None,
            write_queue_capacity: 1024,
            write_batch_max_records: 256,
            write_batch_max_bytes: 1024 * 1024,
        }
    }
}

/// 写入队列中的一条请求。
struct WriteEntry {
    request: BatchAppend,
    reply: Option<ReplySink>,
    approx_bytes: usize,
}

#[derive(Default)]
struct WriterStats {
    queued: AtomicUsize,
    committed: AtomicU64,
    batches: AtomicU64,
    last_batch: AtomicUsize,
}

pub struct EventBus {
    journal: Arc<EventJournal>,
    broadcast: Arc<RwLock<Option<broadcast::Sender<ServerEvent>>>>,
    listeners: Arc<RwLock<Vec<Arc<dyn Fn(&ServerEvent) + Send + Sync>>>>,
    publication_sequence: AtomicU64,
    publication_identity: EpochManager,
    retired: AtomicBool,
    retirement: tokio::sync::watch::Sender<bool>,
    generation: Option<cordis_plugin_sdk::GenerationCancellation>,
    activity: agent_runtime_activity::DetachedWrites,
    writer: WriteQueue,
}

/// 进程内唯一的写入队列：所有总线追加都排进这里，由一个专职线程攒批提交。
///
/// 单写线程天然串行，原先用于串行化追加与通知的互斥锁不再需要；回执在
/// 批次刷盘后回传，语义仍是「已持久化」。
struct WriteQueue {
    sender: std::sync::mpsc::SyncSender<WriteEntry>,
    capacity: usize,
    stats: Arc<WriterStats>,
}

impl EventBus {
    pub fn new(options: EventBusOptions) -> std::io::Result<Arc<Self>> {
        Self::new_with_generation(options, None)
    }

    pub(super) fn new_with_generation(
        options: EventBusOptions,
        generation: Option<cordis_plugin_sdk::GenerationCancellation>,
    ) -> std::io::Result<Arc<Self>> {
        let journal = options
            .journal
            .map(Ok)
            .unwrap_or_else(|| EventJournal::temporary().map(Arc::new))
            .map_err(std::io::Error::other)?;
        let broadcast = Arc::new(RwLock::new(Some(
            broadcast::channel(BROADCAST_CAPACITY).0,
        )));
        let listeners: Arc<RwLock<Vec<Arc<dyn Fn(&ServerEvent) + Send + Sync>>>> =
            Arc::default();
        let stats = Arc::new(WriterStats::default());
        let (sender, receiver) = std::sync::mpsc::sync_channel::<WriteEntry>(
            options.write_queue_capacity.max(1),
        );
        // 门禁与宿主共用同一实例：retire 关闸后写入线程整批拒绝新请求。
        let activity = agent_runtime_activity::DetachedWrites::default();
        // 专职写入线程：攒批（条数/字节封顶，队列排空即提交）后一次刷盘。
        std::thread::Builder::new()
            .name("sse-bus-event-writer".into())
            .spawn({
                let journal = journal.clone();
                let broadcast = broadcast.clone();
                let listeners = listeners.clone();
                let activity = activity.clone();
                let stats = stats.clone();
                let max_records = options.write_batch_max_records.max(1);
                let max_bytes = options.write_batch_max_bytes.max(1);
                move || {
                    writer_loop(
                        receiver,
                        journal,
                        broadcast,
                        listeners,
                        activity,
                        stats,
                        max_records,
                        max_bytes,
                    );
                }
            })
            .expect("spawn sse bus event writer");
        Ok(Arc::new(Self {
            journal,
            broadcast,
            listeners,
            publication_sequence: AtomicU64::new(0),
            publication_identity: EpochManager::new()?,
            retired: AtomicBool::new(false),
            retirement: tokio::sync::watch::channel(false).0,
            generation,
            activity,
            writer: WriteQueue {
                sender,
                capacity: options.write_queue_capacity.max(1),
                stats,
            },
        }))
    }

    pub fn current_epoch(&self) -> String {
        self.publication_identity.current().to_owned()
    }
    pub fn current_event_id(&self) -> String {
        format!("{}:{}", self.journal.identity(), self.journal.position())
    }

    pub fn add_listener(&self, listener: EventListener) {
        let mut listeners = self
            .listeners
            .write()
            .unwrap_or_else(|error| error.into_inner());
        if !self.is_retired() {
            listeners.push(Arc::from(listener));
        }
    }

    pub fn add_scoped_listener(&self, listener: EventListener) -> EventRegistration {
        let listener: Arc<dyn Fn(&ServerEvent) + Send + Sync> = Arc::from(listener);
        {
            let mut listeners = self
                .listeners
                .write()
                .unwrap_or_else(|error| error.into_inner());
            if !self.is_retired() {
                listeners.push(listener.clone());
            }
        }
        let registry = Arc::downgrade(&self.listeners);
        let listener = Arc::downgrade(&listener);
        EventRegistration::new(move || {
            if let (Some(registry), Some(listener)) = (registry.upgrade(), listener.upgrade()) {
                registry
                    .write()
                    .unwrap_or_else(|error| error.into_inner())
                    .retain(|registered| !Arc::ptr_eq(registered, &listener));
            }
        })
    }

    /// 把一条追加排进唯一写入队列；`reply` 为空表示发布方不等结果。
    fn enqueue(&self, request: BatchAppend, reply: Option<ReplySink>) -> Result<(), EventAppendError> {
        if self.is_retired() {
            return Err(EventAppendError::Retired);
        }
        let entry = WriteEntry {
            approx_bytes: approx_request_bytes(&request),
            request,
            reply,
        };
        self.writer.stats.queued.fetch_add(1, Ordering::Release);
        match self.writer.sender.try_send(entry) {
            Ok(()) => Ok(()),
            Err(std::sync::mpsc::TrySendError::Full(_)) => {
                self.writer.stats.queued.fetch_sub(1, Ordering::Release);
                Err(EventAppendError::Busy)
            }
            Err(std::sync::mpsc::TrySendError::Disconnected(_)) => {
                self.writer.stats.queued.fetch_sub(1, Ordering::Release);
                Err(EventAppendError::Unavailable)
            }
        }
    }

    /// 排队并同步等待批次刷盘的回执。
    fn enqueue_and_wait(
        &self,
        request: BatchAppend,
    ) -> Result<EventAppendReceipt, EventAppendError> {
        let (sender, receiver) =
            std::sync::mpsc::sync_channel::<Result<EventAppendReceipt, EventAppendError>>(1);
        let reply: ReplySink = Box::new(move |result| {
            let _ = sender.send(result);
        });
        self.enqueue(request, Some(reply))?;
        receiver
            .recv()
            .map_err(|_| EventAppendError::Unavailable)?
    }

    fn queue_stats(&self) -> WriteQueueStats {
        WriteQueueStats {
            queued: self.writer.stats.queued.load(Ordering::Acquire),
            capacity: self.writer.capacity,
            committed: self.writer.stats.committed.load(Ordering::Acquire),
            batches: self.writer.stats.batches.load(Ordering::Acquire),
            last_batch: self.writer.stats.last_batch.load(Ordering::Acquire),
        }
    }

    pub(super) async fn retire(&self) {
        self.retired.store(true, Ordering::Release);
        self.retirement.send_replace(true);
        self.activity.close_and_drain().await;
        self.broadcast
            .write()
            .unwrap_or_else(|error| error.into_inner())
            .take();
        self.listeners
            .write()
            .unwrap_or_else(|error| error.into_inner())
            .clear();
    }
}

/// 写入线程主循环：阻塞等第一条，随后尽量收满一批（队列排空即提交）。
fn writer_loop(
    receiver: std::sync::mpsc::Receiver<WriteEntry>,
    journal: Arc<EventJournal>,
    broadcast: Arc<RwLock<Option<broadcast::Sender<ServerEvent>>>>,
    listeners: Arc<RwLock<Vec<Arc<dyn Fn(&ServerEvent) + Send + Sync>>>>,
    activity: agent_runtime_activity::DetachedWrites,
    stats: Arc<WriterStats>,
    max_records: usize,
    max_bytes: usize,
) {
    while let Ok(first) = receiver.recv() {
        let mut entries = vec![first];
        let mut bytes = entries[0].approx_bytes;
        while entries.len() < max_records && bytes < max_bytes {
            match receiver.try_recv() {
                Ok(entry) => {
                    bytes += entry.approx_bytes;
                    entries.push(entry);
                }
                Err(_) => break,
            }
        }
        stats.queued.fetch_sub(entries.len(), Ordering::Release);
        commit_batch(
            entries,
            &journal,
            &broadcast,
            &listeners,
            &activity,
            &stats,
        );
    }
}

/// 提交一个批次：一次锁定、一次刷盘；回执在持久化之后回传。
fn commit_batch(
    entries: Vec<WriteEntry>,
    journal: &Arc<EventJournal>,
    broadcast: &Arc<RwLock<Option<broadcast::Sender<ServerEvent>>>>,
    listeners: &Arc<RwLock<Vec<Arc<dyn Fn(&ServerEvent) + Send + Sync>>>>,
    activity: &agent_runtime_activity::DetachedWrites,
    stats: &Arc<WriterStats>,
) {
    // 退役后整批拒绝；已领许可的在途批次照常完成（close_and_drain 会等它）。
    if activity.admit().is_none() {
        for entry in entries {
            reply(entry.reply, Err(EventAppendError::Retired));
        }
        return;
    }
    let previous = journal.position();
    let mut requests = Vec::with_capacity(entries.len());
    let mut replies = Vec::with_capacity(entries.len());
    for entry in entries {
        requests.push(entry.request);
        replies.push(entry.reply);
    }
    let results = journal.append_batch(requests);
    let mut committed = 0;
    for (entry_reply, result) in replies.into_iter().zip(results) {
        let receipt = result.map_err(map_journal_error);
        if let Ok(receipt) = &receipt
            && receipt.event.sequence > previous
        {
            committed += 1;
            notify(broadcast, listeners, &receipt.event);
        }
        reply(entry_reply, receipt);
    }
    stats.committed.fetch_add(committed as u64, Ordering::Release);
    stats.batches.fetch_add(1, Ordering::Release);
    stats.last_batch.store(committed, Ordering::Release);
}

fn reply(sink: Option<ReplySink>, result: Result<EventAppendReceipt, EventAppendError>) {
    if let Some(sink) = sink {
        sink(result);
    }
}

fn map_journal_error(error: JournalError) -> EventAppendError {
    match error {
        JournalError::InvalidPublication
        | JournalError::PublicationConflict
        | JournalError::PublicationExpired => EventAppendError::InvalidContext,
        _ => EventAppendError::Unavailable,
    }
}

/// 广播和进程内监听器只对新增事实触发；去重命中的回执不再通知。
fn notify(
    broadcast: &Arc<RwLock<Option<broadcast::Sender<ServerEvent>>>>,
    listeners: &Arc<RwLock<Vec<Arc<dyn Fn(&ServerEvent) + Send + Sync>>>>,
    event: &ServerEvent,
) {
    if let Some(sender) = broadcast
        .read()
        .unwrap_or_else(|error| error.into_inner())
        .as_ref()
    {
        let _ = sender.send(event.clone());
    }
    let listeners = listeners
        .read()
        .unwrap_or_else(|error| error.into_inner())
        .clone();
    for listener in listeners {
        if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| listener(event))).is_err() {
            tracing::warn!(target: "codeagent_sse_event_bus", "event_listener_panicked");
        }
    }
}

/// 请求体量的粗略估算：只用于批次的字节封顶，不精确。
fn approx_request_bytes(request: &BatchAppend) -> usize {
    128
        + request.publication_key.len()
        + request.input.event_type.len()
        + approx_payload_bytes(&request.input.payload)
}

fn approx_payload_bytes(value: &serde_json::Value) -> usize {
    match value {
        serde_json::Value::String(text) => text.len() + 2,
        serde_json::Value::Object(fields) => fields
            .iter()
            .map(|(key, value)| key.len() + 2 + approx_payload_bytes(value))
            .sum::<usize>()
            + 16,
        serde_json::Value::Array(items) => {
            items.iter().map(approx_payload_bytes).sum::<usize>() + 8
        }
        _ => 8,
    }
}

impl SseEventBusBackend for EventBus {
    fn journal(&self) -> Arc<EventJournal> {
        self.journal.clone()
    }
    fn append(&self, input: EventAppendInput) -> Result<EventAppendReceipt, EventAppendError> {
        let sequence = self
            .publication_sequence
            .try_update(Ordering::AcqRel, Ordering::Acquire, |value| {
                value.checked_add(1)
            })
            .map_err(|_| EventAppendError::SequenceExhausted)?;
        self.enqueue_and_wait(BatchAppend {
            workspace: None,
            publication_key: format!("{}:{sequence}", self.publication_identity.current()),
            issued_at: time::OffsetDateTime::now_utc().unix_timestamp_nanos() as i64,
            input,
        })
    }
    fn append_publication(
        &self,
        workspace: Option<String>,
        key: String,
        issued_at: i64,
        input: EventAppendInput,
    ) -> Result<EventAppendReceipt, EventAppendError> {
        self.enqueue_and_wait(BatchAppend {
            workspace,
            publication_key: key,
            issued_at,
            input,
        })
    }
    fn enqueue_publication(
        &self,
        request: BatchAppend,
        reply: Option<ReplySink>,
    ) -> Result<(), EventAppendError> {
        self.enqueue(request, reply)
    }
    fn next_publication_key(&self) -> Result<(String, i64), EventAppendError> {
        let sequence = self
            .publication_sequence
            .try_update(Ordering::AcqRel, Ordering::Acquire, |value| {
                value.checked_add(1)
            })
            .map_err(|_| EventAppendError::SequenceExhausted)?;
        Ok((
            format!("{}:{sequence}", self.publication_identity.current()),
            time::OffsetDateTime::now_utc().unix_timestamp_nanos() as i64,
        ))
    }
    fn write_queue_stats(&self) -> WriteQueueStats {
        self.queue_stats()
    }
    fn is_retired(&self) -> bool {
        self.retired.load(Ordering::Acquire)
            || self
                .generation
                .as_ref()
                .is_some_and(|generation| generation.is_cancelled())
    }
    fn retirement(&self) -> tokio::sync::watch::Receiver<bool> {
        self.retirement.subscribe()
    }
    fn subscribe(&self) -> broadcast::Receiver<ServerEvent> {
        if !self.is_retired()
            && let Some(sender) = self
                .broadcast
                .read()
                .unwrap_or_else(|error| error.into_inner())
                .as_ref()
        {
            return sender.subscribe();
        }
        broadcast::channel(BROADCAST_CAPACITY).1
    }
    fn epoch(&self) -> String {
        self.current_epoch()
    }
    fn current_event_id(&self) -> String {
        self.current_event_id()
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/plugin/sse_event_bus/bus.rs"]
mod bus_tests;
