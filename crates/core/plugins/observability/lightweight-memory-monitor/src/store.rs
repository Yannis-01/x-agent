//! 样本存储：保存最新样本、最近一段时间的样本和两个边界点样本，对外只读发布，并供指标回调读取。
//! 读取不加锁、不做 I/O；只有一个写者，由 `SampleWriter` 独占。
pub(crate) mod cell;

use crate::store::cell::{
    LIFECYCLE_BYTES_EXPORTED, LIFECYCLE_FAULTS_EXPORTED, LIFECYCLE_SESSIONS_EXPORTED,
    LIFECYCLE_UPTIME_EXPORTED, LifecycleCell, SampleCell,
};
use lightweight_memory_monitor_contracts::services::MemorySampling;
use lightweight_memory_monitor_contracts::{
    LifecycleSample, LifecycleTrigger, MemorySample, SampleRange,
};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use tokio::sync::Notify;

/// 最近样本的保留上限：30 秒间隔下的一小时。
pub(crate) const HISTORY_CAPACITY: u64 = 120;

/// 四项边界点指标之一，用来记录一个边界点的导出进度。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum LifecycleMetric {
    /// 边界点内存。
    Bytes,
    /// 边界点活跃会话数。
    Sessions,
    /// 边界点缺页次数。
    Faults,
    /// 进程运行时长。
    Uptime,
}

impl LifecycleMetric {
    fn bit(self) -> u32 {
        match self {
            Self::Bytes => LIFECYCLE_BYTES_EXPORTED,
            Self::Sessions => LIFECYCLE_SESSIONS_EXPORTED,
            Self::Faults => LIFECYCLE_FAULTS_EXPORTED,
            Self::Uptime => LIFECYCLE_UPTIME_EXPORTED,
        }
    }
}

/// 采样任务的状态。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SamplingStatus {
    /// 采样未启用。
    Inactive,
    /// 采样任务运行中。
    Active,
    /// 定时任务重复 panic，采样已停用。
    Disabled,
}

struct Inner {
    latest: SampleCell,
    history: Box<[SampleCell]>,
    startup: LifecycleCell,
    shutdown: LifecycleCell,
    status: AtomicU8,
    collected: AtomicBool,
    shutdown_exported: AtomicBool,
    shutdown_notified: Notify,
}

/// 内存样本的只读存储。读取不加锁、不做 I/O；样本不存在时返回空。
#[derive(Clone)]
pub struct MemorySampleStore(Arc<Inner>);

impl MemorySampleStore {
    /// 新建空存储。
    pub fn new() -> Self {
        // PANIC-SAFETY: the history holds a fixed, compile-time number of small cells; the
        // allocation is bounded and cannot depend on external input.
        let history: Box<[SampleCell]> = (0..HISTORY_CAPACITY)
            .map(|_| SampleCell::new())
            .collect::<Vec<_>>()
            .into_boxed_slice();
        Self(Arc::new(Inner {
            latest: SampleCell::new(),
            history,
            startup: LifecycleCell::new(),
            shutdown: LifecycleCell::new(),
            status: AtomicU8::new(0),
            collected: AtomicBool::new(false),
            shutdown_exported: AtomicBool::new(false),
            shutdown_notified: Notify::new(),
        }))
    }

    /// 最新样本；样本还不存在时返回空。
    pub fn latest(&self) -> Option<MemorySample> {
        self.0.latest.read()
    }

    /// 采集时刻落在 `range` 内的样本，按采集顺序升序；起点不小于终点时返回空列表。
    pub fn recent(&self, range: SampleRange) -> Vec<MemorySample> {
        if range.start >= range.end {
            return Vec::new();
        }
        let mut samples: Vec<MemorySample> = self
            .0
            .history
            .iter()
            .filter_map(SampleCell::read)
            .filter(|sample| range.start <= sample.taken_at && sample.taken_at < range.end)
            .collect();
        samples.sort_unstable_by_key(|sample| sample.seq);
        samples
    }

    /// 指定触发点的边界点样本；该边界点还不存在时返回空。
    pub fn lifecycle(&self, trigger: LifecycleTrigger) -> Option<LifecycleSample> {
        self.cell(trigger).read()
    }

    /// 采样任务的状态。
    pub fn sampling_status(&self) -> SamplingStatus {
        match self.0.status.load(Ordering::Acquire) {
            1 => SamplingStatus::Active,
            2 => SamplingStatus::Disabled,
            _ => SamplingStatus::Inactive,
        }
    }

    /// 等待导出的边界点样本；尚未采集或已被导出回调取走后返回空。
    pub(crate) fn pending(&self, trigger: LifecycleTrigger) -> Option<LifecycleSample> {
        let cell = self.cell(trigger);
        cell.is_pending().then(|| cell.read()).flatten()
    }

    /// 清掉边界点的待导出标记；返回调用者是否是清除它的人。只在单元测试中直接调用；
    /// 生产路径由 `mark_lifecycle_exported` 在四项指标齐全时清除。
    #[cfg(test)]
    pub(crate) fn clear_pending(&self, trigger: LifecycleTrigger) -> bool {
        self.cell(trigger).clear_pending()
    }

    /// 记录一项边界点指标已导出；四项指标齐全时这个边界点才算导出完成，
    /// 此时清掉待导出标记并返回真。
    pub(crate) fn mark_lifecycle_exported(
        &self,
        trigger: LifecycleTrigger,
        metric: LifecycleMetric,
    ) -> bool {
        let cell = self.cell(trigger);
        if cell.mark_exported(metric.bit()) {
            cell.clear_pending();
            true
        } else {
            false
        }
    }

    /// 记录本代次已经发生过一次导出读取。
    pub(crate) fn mark_collected(&self) {
        self.0.collected.store(true, Ordering::Release);
    }

    /// 本代次是否已经发生过导出读取。
    pub(crate) fn is_collected(&self) -> bool {
        self.0.collected.load(Ordering::Acquire)
    }

    /// 等待退出边界点被导出回调读取一次。
    pub(crate) async fn wait_shutdown_exported(&self) {
        let notified = self.0.shutdown_notified.notified();
        let mut notified = std::pin::pin!(notified);
        notified.as_mut().enable();
        if self.is_shutdown_exported() {
            return;
        }
        notified.as_mut().await;
    }

    /// 通知退出边界点已被导出回调读取。
    pub(crate) fn notify_shutdown_exported(&self) {
        self.0.shutdown_exported.store(true, Ordering::Release);
        self.0.shutdown_notified.notify_waiters();
    }

    /// 退出边界点是否已被导出回调读取。
    pub(crate) fn is_shutdown_exported(&self) -> bool {
        self.0.shutdown_exported.load(Ordering::Acquire)
    }

    /// 取得唯一的写者。
    pub fn writer(&self) -> SampleWriter {
        SampleWriter(self.clone())
    }

    fn cell(&self, trigger: LifecycleTrigger) -> &LifecycleCell {
        match trigger {
            LifecycleTrigger::Startup => &self.0.startup,
            LifecycleTrigger::Shutdown => &self.0.shutdown,
        }
    }
}

impl Default for MemorySampleStore {
    fn default() -> Self {
        Self::new()
    }
}

impl MemorySampling for MemorySampleStore {
    fn latest(&self) -> Option<MemorySample> {
        MemorySampleStore::latest(self)
    }

    fn recent(&self, range: SampleRange) -> Vec<MemorySample> {
        MemorySampleStore::recent(self, range)
    }

    fn lifecycle(&self, trigger: LifecycleTrigger) -> Option<LifecycleSample> {
        MemorySampleStore::lifecycle(self, trigger)
    }
}

/// 样本存储的唯一写者；不实现 `Clone`，由采样任务独占。
pub struct SampleWriter(MemorySampleStore);

impl SampleWriter {
    /// 写入一条周期样本：更新最新样本，并写入有界历史环中最旧的位置。
    pub fn push_periodic(&self, sample: MemorySample) {
        let index = usize::try_from(sample.seq.wrapping_sub(1) % HISTORY_CAPACITY).unwrap_or(0);
        if let Some(cell) = self.0.0.history.get(index) {
            cell.write(&sample);
        }
        self.0.0.latest.write(&sample);
    }

    /// 写入一条边界点样本并标记为待导出。
    pub fn push_lifecycle(&self, sample: LifecycleSample) {
        self.0.cell(sample.trigger).write(&sample);
    }

    /// 更新采样任务的状态。
    pub fn set_status(&self, status: SamplingStatus) {
        let code = match status {
            SamplingStatus::Inactive => 0,
            SamplingStatus::Active => 1,
            SamplingStatus::Disabled => 2,
        };
        self.0.0.status.store(code, Ordering::Release);
    }
}

#[cfg(test)]
#[path = "../tests/unit/store/tests.rs"]
mod tests;
