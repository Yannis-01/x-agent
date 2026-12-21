//! 总线写入队列：有界、满了等待（背压），额度随排空速率动态调节。
//!
//! 队列容量是「在途额度」。写入线程按排空速率估计在目标等待时间内能消化
//! 多少条（Little 定律），据此有节制地伸缩，上下限可配置。容量满时不再
//! 拒收：发布方原地等待，压力顺着 Cordis 的同步回调顶回生产者，系统收敛
//! 到写入线程的速度；持续过载属于容量问题，交给物理扩容。缩容只影响后续
//! 接纳，已入队请求照常处理。
//!
//! 多个发布方同时等待容量时，醒来后的入队顺序以锁的获取顺序为准（与标准
//! 库有界通道一致）；同一来源的保序由该来源自己串行发布保证。

use agent_event_journal::BatchAppend;
use core_contracts::sse_event::{EventAppendError, EventAppendReceipt};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

/// 回执回传：同步等待或异步回调都经由它。
pub(crate) type ReplySink = Box<dyn FnOnce(Result<EventAppendReceipt, EventAppendError>) + Send>;

/// 仅在首次提交成功后、广播前更新会话预览。
pub(crate) type CommitObserver = Box<dyn FnOnce() + Send>;

/// 写入队列中的一条请求。
pub(crate) struct WriteEntry {
    pub(crate) request: BatchAppend,
    pub(crate) traceparent: Option<String>,
    pub(crate) reply: Option<ReplySink>,
    pub(crate) on_commit: Option<CommitObserver>,
    /// 批次字节封顶用的粗略估算。
    pub(crate) approx_bytes: usize,
}

impl WriteEntry {
    pub(crate) fn new(
        request: BatchAppend,
        reply: Option<ReplySink>,
        on_commit: Option<CommitObserver>,
    ) -> Self {
        // Snapshot before queueing, never at replay. Do not persist or broadcast
        // vendor state, journey IDs, request headers or unrelated session IDs.
        let session = request.input.session_id.as_deref();
        let traceparent = agent_observation::current_context()
            .filter(|ctx| ctx.session_id().is_none() || ctx.session_id() == session)
            .map(|ctx| ctx.traceparent().to_owned());
        let approx_bytes =
            approx_request_bytes(&request) + traceparent.as_ref().map_or(0, String::len);
        Self {
            request,
            traceparent,
            reply,
            on_commit,
            approx_bytes,
        }
    }
}

#[derive(Default)]
pub(crate) struct WriterStats {
    pub(crate) queued: AtomicUsize,
    pub(crate) committed: AtomicU64,
    pub(crate) batches: AtomicU64,
    pub(crate) last_batch: AtomicUsize,
    /// 发布方等待容量的事件次数：背压发生的直接证据。
    pub(crate) waits: AtomicU64,
    /// 写入线程的排空速率估计（条/秒）。
    pub(crate) drain_per_second: AtomicU64,
}

/// 接收侧统一写入队列的观测快照。
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct WriteQueueStats {
    /// 当前排队条数（不含正在提交的批次）。
    pub queued: usize,
    /// 当前在途容量（动态额度）。
    pub capacity: usize,
    /// 提交成功的累计条数（按事件计）。
    pub committed: u64,
    /// 提交批次的累计次数。
    pub batches: u64,
    /// 最近一个批次的条数。
    pub last_batch: usize,
    /// 发布方等待容量的累计次数。
    pub waits: u64,
    /// 排空速率估计（条/秒）。
    pub drain_per_second: u64,
}

/// 进程内唯一的写入队列。
pub(crate) struct BoundedQueue {
    entries: Mutex<VecDeque<WriteEntry>>,
    not_empty: Condvar,
    not_full: Condvar,
    capacity: AtomicUsize,
    closed: AtomicBool,
    stats: Arc<WriterStats>,
}

impl BoundedQueue {
    pub(crate) fn new(capacity: usize, stats: Arc<WriterStats>) -> Arc<Self> {
        Arc::new(Self {
            entries: Mutex::default(),
            not_empty: Condvar::new(),
            not_full: Condvar::new(),
            capacity: AtomicUsize::new(capacity.max(1)),
            closed: AtomicBool::new(false),
            stats,
        })
    }

    pub(crate) fn capacity(&self) -> usize {
        self.capacity.load(Ordering::Acquire)
    }

    pub(crate) fn set_capacity(&self, value: usize) {
        let value = value.max(1);
        let previous = self.capacity.swap(value, Ordering::AcqRel);
        if value > previous {
            // 扩容立即放行等待者；缩容不影响已入队，只拦住后续接纳。
            // 持锁唤醒，关闭「已检查未入睡」窗口，杜绝丢唤醒。
            let _guard = self.lock();
            self.not_full.notify_all();
        }
    }

    pub(crate) fn close(&self) {
        self.closed.store(true, Ordering::Release);
        {
            // 持锁唤醒两个方向的等待者：生产者收到关闭，写线程收到退出。
            let _guard = self.lock();
            self.not_empty.notify_all();
            self.not_full.notify_all();
        }
    }

    fn is_closed(&self) -> bool {
        self.closed.load(Ordering::Acquire)
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, VecDeque<WriteEntry>> {
        self.entries
            .lock()
            .unwrap_or_else(|error| error.into_inner())
    }

    /// 阻塞入队：容量已满时原地等待（背压）；队列关闭返回 Unavailable。
    ///
    /// 在 tokio 多线程环境内的调用方应先经 `park_blocking` 腾挪本线程上的
    /// 其他任务，或从阻塞线程池调用。
    pub(crate) fn push_blocking(&self, entry: WriteEntry) -> Result<(), EventAppendError> {
        let mut entry = Some(entry);
        let mut queue = self.lock();
        loop {
            if self.is_closed() {
                return Err(EventAppendError::Unavailable);
            }
            if queue.len() < self.capacity() {
                queue.push_back(entry.take().expect("entry is only taken on success"));
                self.stats.queued.fetch_add(1, Ordering::Release);
                self.not_empty.notify_one();
                return Ok(());
            }
            self.stats.waits.fetch_add(1, Ordering::Relaxed);
            queue = self
                .not_full
                .wait(queue)
                .unwrap_or_else(|error| error.into_inner());
        }
    }

    /// 异步入队：有空位直接进；满了转到阻塞线程池等待容量。
    pub(crate) async fn push_async(
        self: &Arc<Self>,
        entry: WriteEntry,
    ) -> Result<(), EventAppendError> {
        {
            let mut queue = self.lock();
            if self.is_closed() {
                return Err(EventAppendError::Unavailable);
            }
            if queue.len() < self.capacity() {
                queue.push_back(entry);
                self.stats.queued.fetch_add(1, Ordering::Release);
                self.not_empty.notify_one();
                return Ok(());
            }
        }
        let queue = Arc::clone(self);
        tokio::task::spawn_blocking(move || queue.push_blocking(entry))
            .await
            .map_err(|_| EventAppendError::Unavailable)?
    }

    /// 取一个批次：阻塞等第一条，随后尽量收满（条数/字节封顶，队列空即收手）。
    /// 返回 `None` 表示队列已关闭且已清空，写线程应当退出。
    pub(crate) fn pop_batch(
        &self,
        max_records: usize,
        max_bytes: usize,
    ) -> Option<Vec<WriteEntry>> {
        let mut queue = self.lock();
        let first = loop {
            if let Some(first) = queue.pop_front() {
                break first;
            }
            if self.is_closed() {
                return None;
            }
            queue = self
                .not_empty
                .wait(queue)
                .unwrap_or_else(|error| error.into_inner());
        };
        let mut batch = Vec::with_capacity(1);
        let mut bytes = first.approx_bytes;
        batch.push(first);
        while batch.len() < max_records && bytes < max_bytes {
            let Some(entry) = queue.pop_front() else {
                break;
            };
            bytes += entry.approx_bytes;
            batch.push(entry);
        }
        Some(batch)
    }

    /// 一个批次提交完成后释放容量，唤醒等待的发布方。
    pub(crate) fn release_space(&self) {
        // 持锁唤醒：等待者要么已在条件变量上入睡，要么持锁检查中，
        // 两个状态都不可能错过这次通知。
        let _guard = self.lock();
        self.not_full.notify_all();
    }
}

/// 在 tokio 多线程运行时里执行会阻塞的写入操作：先把本线程上的其他任务
/// 腾挪走，避免背压等待饿死无关任务；无运行时上下文时直接执行。
pub(crate) fn park_blocking<T>(work: impl FnOnce() -> T) -> T {
    match tokio::runtime::Handle::try_current().map(|handle| handle.runtime_flavor()) {
        Ok(tokio::runtime::RuntimeFlavor::MultiThread) => tokio::task::block_in_place(work),
        _ => work(),
    }
}

/// 额度调节器：按写入线程的排空速率伸缩在途容量。
///
/// 容量取「目标等待时间内能消化的条数」（Little 定律）：磁盘快则额度大、
/// 突发缓冲深；磁盘慢则额度小、背压早。单次调节有幅度上限，避免速率抖动
/// 让容量来回打摆；预热期不调节。
pub(crate) struct CreditController {
    min_capacity: usize,
    max_capacity: usize,
    target_wait: Duration,
    rate: f64,
    samples: u64,
    current: usize,
}

/// 预热批次数：攒够样本前不调节，避免冷启动把额度压扁。
const CREDIT_WARMUP_BATCHES: u64 = 8;
/// 单次调节的最大升降幅度（相对当前容量）。
const CREDIT_STEP_FRACTION: f64 = 0.25;

impl CreditController {
    pub(crate) fn new(min_capacity: usize, max_capacity: usize, target_wait: Duration) -> Self {
        Self {
            min_capacity: min_capacity.max(1),
            max_capacity: max_capacity.max(min_capacity.max(1)),
            target_wait,
            rate: 0.0,
            samples: 0,
            // 从上限起步：冷启动的突发先有缓冲，速率稳定后再收敛。
            current: max_capacity,
        }
    }

    /// 排空速率的指数滑动平均（条/秒）。
    pub(crate) fn rate(&self) -> f64 {
        self.rate
    }

    /// 观察一个批次并返回新的在途容量。
    pub(crate) fn observe_batch(&mut self, committed: usize, elapsed: Duration) -> usize {
        let seconds = elapsed.as_secs_f64();
        if committed == 0 || seconds <= 0.0 {
            return self.current;
        }
        let rate = committed as f64 / seconds;
        self.rate = if self.samples == 0 {
            rate
        } else {
            self.rate * 0.9 + rate * 0.1
        };
        self.samples += 1;
        if self.samples <= CREDIT_WARMUP_BATCHES {
            return self.current;
        }
        let proposed = (self.rate * self.target_wait.as_secs_f64())
            .round()
            .clamp(self.min_capacity as f64, self.max_capacity as f64);
        let step = ((self.current as f64) * CREDIT_STEP_FRACTION)
            .ceil()
            .max(1.0) as usize;
        self.current = proposed
            .clamp(
                (self.current.saturating_sub(step)) as f64,
                (self.current + step) as f64,
            )
            .clamp(self.min_capacity as f64, self.max_capacity as f64)
            as usize;
        self.current
    }
}

/// 请求体量的粗略估算：只用于批次的字节封顶，不精确。
pub(crate) fn approx_request_bytes(request: &BatchAppend) -> usize {
    128 + request.publication_key.len()
        + request.input.event_type.len()
        + approx_payload_bytes(&request.input.payload)
}

fn approx_payload_bytes(value: &serde_json::Value) -> usize {
    match value {
        serde_json::Value::String(text) => text.len() + 2,
        serde_json::Value::Object(fields) => {
            fields
                .iter()
                .map(|(key, value)| key.len() + 2 + approx_payload_bytes(value))
                .sum::<usize>()
                + 16
        }
        serde_json::Value::Array(items) => {
            items.iter().map(approx_payload_bytes).sum::<usize>() + 8
        }
        _ => 8,
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/plugin/sse_event_bus/write_queue.rs"]
mod tests;
