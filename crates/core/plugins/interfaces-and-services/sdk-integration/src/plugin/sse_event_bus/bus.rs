use super::write_queue::{
    BoundedQueue, CommitObserver, CreditController, ReplySink, WriteEntry, WriterStats,
    approx_request_bytes, park_blocking,
};
use super::{epoch::EpochManager, service::SseEventBusBackend};
use agent_event_journal::{BatchAppend, EventJournal, JournalError};
use core_contracts::sse_event::{
    EventAppendError, EventAppendInput, EventAppendReceipt, EventRegistration, ServerEvent,
};
use std::sync::{
    Arc, RwLock,
    atomic::{AtomicBool, AtomicU64, Ordering},
};
use std::time::{Duration, Instant};
use tokio::sync::broadcast;

pub use super::write_queue::WriteQueueStats;

pub const BROADCAST_CAPACITY: usize = 4096;

/// 事件监听器：进程内扩展钩子，事件发布后同步回调。
///
/// 监听器在写入线程上执行，不得发布新事件（会等待自己造成死锁）。
pub type EventListener = Box<dyn Fn(&ServerEvent) + Send + Sync>;

#[derive(Clone)]
pub struct EventBusOptions {
    pub journal: Option<Arc<EventJournal>>,
    /// 在途额度的上限与初始值；满了等待（背压），不拒收。
    pub write_queue_capacity: usize,
    /// 在途额度的下限。
    pub write_queue_min_capacity: usize,
    /// 目标等待时间：额度按「排空速率 × 目标等待」伸缩（Little 定律）。
    pub write_queue_target_wait: Duration,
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
            write_queue_min_capacity: 16,
            write_queue_target_wait: Duration::from_millis(250),
            write_batch_max_records: 256,
            write_batch_max_bytes: 1024 * 1024,
        }
    }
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
    queue: Arc<BoundedQueue>,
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
        let broadcast = Arc::new(RwLock::new(Some(broadcast::channel(BROADCAST_CAPACITY).0)));
        let listeners: Arc<RwLock<Vec<Arc<dyn Fn(&ServerEvent) + Send + Sync>>>> = Arc::default();
        let stats = Arc::new(WriterStats::default());
        let queue = BoundedQueue::new(options.write_queue_capacity, stats.clone());
        // 门禁与宿主共用同一实例：retire 关闸后写入线程整批拒绝新请求。
        let activity = agent_runtime_activity::DetachedWrites::default();
        // 专职写入线程：攒批（条数/字节封顶，队列排空即提交）后一次刷盘，
        // 并按排空速率调节在途额度。
        std::thread::Builder::new()
            .name("sse-bus-event-writer".into())
            .spawn({
                let journal = journal.clone();
                let broadcast = broadcast.clone();
                let listeners = listeners.clone();
                let activity = activity.clone();
                let stats = stats.clone();
                let queue = queue.clone();
                let max_records = options.write_batch_max_records.max(1);
                let max_bytes = options.write_batch_max_bytes.max(1);
                let mut credit = CreditController::new(
                    options.write_queue_min_capacity,
                    options.write_queue_capacity,
                    options.write_queue_target_wait,
                );
                move || {
                    writer_loop(
                        queue,
                        journal,
                        broadcast,
                        listeners,
                        activity,
                        stats,
                        max_records,
                        max_bytes,
                        credit,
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
            queue,
            stats,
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

    /// 把一条追加排进唯一写入队列：容量已满时原地等待（背压）。
    /// `reply` 为空表示发布方不等结果。
    fn enqueue(
        &self,
        request: BatchAppend,
        reply: Option<ReplySink>,
        on_commit: Option<CommitObserver>,
    ) -> Result<(), EventAppendError> {
        if self.is_retired() {
            return Err(EventAppendError::Retired);
        }
        let entry = WriteEntry {
            approx_bytes: approx_request_bytes(&request),
            request,
            reply,
            on_commit,
            queued_at: Instant::now(),
        };
        // 等待容量是设计好的背压；调用方负责在 tokio 环境下先腾挪任务。
        self.queue.push_blocking(entry)
    }

    /// 排队并同步等待批次刷盘的回执。
    fn enqueue_and_wait(
        &self,
        request: BatchAppend,
        on_commit: Option<CommitObserver>,
    ) -> Result<EventAppendReceipt, EventAppendError> {
        let (sender, receiver) =
            std::sync::mpsc::sync_channel::<Result<EventAppendReceipt, EventAppendError>>(1);
        let reply: ReplySink = Box::new(move |result| {
            let _ = sender.send(result);
        });
        park_blocking(move || {
            self.enqueue(request, Some(reply), on_commit)?;
            receiver.recv().map_err(|_| EventAppendError::Unavailable)?
        })
    }

    fn queue_stats(&self) -> WriteQueueStats {
        WriteQueueStats {
            queued: self.stats.queued.load(Ordering::Acquire),
            capacity: self.queue.capacity(),
            committed: self.stats.committed.load(Ordering::Acquire),
            batches: self.stats.batches.load(Ordering::Acquire),
            last_batch: self.stats.last_batch.load(Ordering::Acquire),
            waits: self.stats.waits.load(Ordering::Acquire),
            drain_per_second: self.stats.drain_per_second.load(Ordering::Acquire),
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

impl Drop for EventBus {
    fn drop(&mut self) {
        // 最后一个引用消失：关闭队列唤醒写线程，清尾后退出，线程不泄漏。
        self.queue.close();
    }
}

/// 写入线程主循环：阻塞等第一条，随后尽量收满一批（队列排空即提交）。
fn writer_loop(
    queue: Arc<BoundedQueue>,
    journal: Arc<EventJournal>,
    broadcast: Arc<RwLock<Option<broadcast::Sender<ServerEvent>>>>,
    listeners: Arc<RwLock<Vec<Arc<dyn Fn(&ServerEvent) + Send + Sync>>>>,
    activity: agent_runtime_activity::DetachedWrites,
    stats: Arc<WriterStats>,
    max_records: usize,
    max_bytes: usize,
    mut credit: CreditController,
) {
    while let Some(entries) = queue.pop_batch(max_records, max_bytes) {
        stats.queued.fetch_sub(entries.len(), Ordering::Release);
        let started = Instant::now();
        let committed = commit_batch(entries, &journal, &broadcast, &listeners, &activity, &stats);
        // 先放行等待的发布方，再调节额度：等待者能立刻用上释放的容量。
        queue.release_space();
        let capacity = credit.observe_batch(committed, started.elapsed());
        queue.set_capacity(capacity);
        stats
            .drain_per_second
            .store(credit.rate() as u64, Ordering::Release);
    }
}

/// 提交一个批次：一次锁定、一次刷盘；回执在持久化之后回传。
/// 返回本批次新增事实的条数。
fn commit_batch(
    entries: Vec<WriteEntry>,
    journal: &Arc<EventJournal>,
    broadcast: &Arc<RwLock<Option<broadcast::Sender<ServerEvent>>>>,
    listeners: &Arc<RwLock<Vec<Arc<dyn Fn(&ServerEvent) + Send + Sync>>>>,
    activity: &agent_runtime_activity::DetachedWrites,
    stats: &Arc<WriterStats>,
) -> usize {
    // 退役后整批拒绝；已领许可的在途批次照常完成（close_and_drain 会等它）。
    let Some(_permit) = activity.admit() else {
        for entry in entries {
            reply(entry.reply, Err(EventAppendError::Retired));
        }
        return 0;
    };
    let mut previous = journal.position();
    let mut requests = Vec::with_capacity(entries.len());
    let mut replies = Vec::with_capacity(entries.len());
    for entry in entries {
        requests.push(entry.request);
        replies.push((entry.reply, entry.on_commit));
    }
    let results = journal.append_batch(requests);
    let mut committed = 0;
    for ((entry_reply, on_commit), result) in replies.into_iter().zip(results) {
        let receipt = result.map_err(map_journal_error);
        if let Ok(receipt) = &receipt
            && receipt.event.sequence > previous
        {
            // 同批的重试也会拿到原回执，逐项推进序号以免重复拼接和广播。
            previous = receipt.event.sequence;
            committed += 1;
            if let Some(observe) = on_commit
                && std::panic::catch_unwind(std::panic::AssertUnwindSafe(observe)).is_err()
            {
                tracing::warn!(target: "codeagent_sse_event_bus", "progress_observer_panicked");
            }
            notify(broadcast, listeners, &receipt.event);
        }
        reply(entry_reply, receipt);
    }
    stats
        .committed
        .fetch_add(committed as u64, Ordering::Release);
    stats.batches.fetch_add(1, Ordering::Release);
    stats.last_batch.store(committed, Ordering::Release);
    committed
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
        self.enqueue_and_wait(
            BatchAppend {
                workspace: None,
                publication_key: format!("{}:{sequence}", self.publication_identity.current()),
                issued_at: time::OffsetDateTime::now_utc().unix_timestamp_nanos() as i64,
                input,
            },
            None,
        )
    }
    fn append_with_observer(
        &self,
        workspace: Option<String>,
        key: String,
        issued_at: i64,
        input: EventAppendInput,
        on_commit: Option<CommitObserver>,
    ) -> Result<EventAppendReceipt, EventAppendError> {
        self.enqueue_and_wait(
            BatchAppend {
                workspace,
                publication_key: key,
                issued_at,
                input,
            },
            on_commit,
        )
    }
    fn enqueue_publication(
        &self,
        request: BatchAppend,
        reply: Option<ReplySink>,
    ) -> Result<(), EventAppendError> {
        park_blocking(move || self.enqueue(request, reply, None))
    }
    fn enqueue_publication_async(
        &self,
        request: BatchAppend,
        reply: Option<ReplySink>,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), EventAppendError>> + Send>>
    {
        let queue = self.queue.clone();
        let entry = WriteEntry {
            approx_bytes: approx_request_bytes(&request),
            request,
            reply,
            on_commit: None,
            queued_at: Instant::now(),
        };
        Box::pin(async move { queue.push_async(entry).await })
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
