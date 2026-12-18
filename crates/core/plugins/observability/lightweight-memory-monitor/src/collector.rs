//! 采集：读取器的 trait 与编排一次采集的 `MemoryCollector`。
pub(crate) mod reader;

use crate::collector::reader::{HostMemoryReader, SelfMemoryReader};
use lightweight_memory_monitor_contracts::{
    HostMemory, LifecycleSample, LifecycleTrigger, MemorySample, SelfMemory,
};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime};

/// 数值的合理范围上限：2 的 60 次方字节，读到的值大于它时按读取失败处理。
const PLAUSIBLE_LIMIT: u64 = 1 << 60;

/// 设计规定的单次采集读取耗时上限。
pub(crate) const DEFAULT_COLLECT_TIMEOUT: Duration = Duration::from_millis(1);

/// 当前活跃会话数的来源；来源不可用时返回空。
pub(crate) trait ActiveSessions: Send + Sync {
    /// 当前活跃会话数；读取不到时为空。
    fn count(&self) -> Option<u64>;
}

/// 编排一次采集：依次读取自身进程内存、宿主机内存与活跃会话数，汇总为一份样本。
/// 两个入口都不返回错误：读取失败或超时的数据项为空。调用方把它们放在 blocking pool 中执行。
pub(crate) struct MemoryCollector {
    self_reader: Box<dyn SelfMemoryReader>,
    host_reader: Option<Box<dyn HostMemoryReader>>,
    sessions: Box<dyn ActiveSessions>,
    collect_timeout: Duration,
    sequence: AtomicU64,
    /// 进程启动时刻只在首次读取边界点时取得一次；读取失败时保持为空。
    process_start: OnceLock<Option<SystemTime>>,
}

impl MemoryCollector {
    /// `host_reader` 为空表示关闭宿主机内存采集。
    pub(crate) fn new(
        self_reader: Box<dyn SelfMemoryReader>,
        host_reader: Option<Box<dyn HostMemoryReader>>,
        sessions: Box<dyn ActiveSessions>,
        collect_timeout: Duration,
    ) -> Self {
        Self {
            self_reader,
            host_reader,
            sessions,
            collect_timeout,
            sequence: AtomicU64::new(0),
            process_start: OnceLock::new(),
        }
    }

    /// 执行一次周期采集。
    pub(crate) fn collect(&self) -> MemorySample {
        let (taken_at, deadline) = self.start();
        let self_memory = self.read_before(deadline, || {
            self.self_reader.read().ok().and_then(narrow_memory)
        });
        let host = self.host_reader.as_ref().and_then(|reader| {
            self.read_before(deadline, || reader.read().ok().and_then(narrow_host))
        });
        let active_sessions = self.read_before(deadline, || self.sessions.count());
        let incomplete = self_memory.is_none()
            || (self.host_reader.is_some() && host.is_none())
            || active_sessions.is_none();
        MemorySample {
            seq: take_sequence(&self.sequence),
            taken_at,
            self_memory,
            host,
            active_sessions,
            incomplete,
        }
    }

    /// 采集一次边界点：不读宿主机内存，另外计算进程运行时长。
    pub(crate) fn collect_lifecycle(&self, trigger: LifecycleTrigger) -> LifecycleSample {
        let (taken_at, deadline) = self.start();
        let self_memory = self.read_before(deadline, || {
            self.self_reader.read().ok().and_then(narrow_memory)
        });
        let active_sessions = self.read_before(deadline, || self.sessions.count());
        let uptime_seconds = self
            .process_start
            .get_or_init(|| self.self_reader.process_start_time().ok())
            .and_then(|start| taken_at.duration_since(start).ok())
            .map(|since| since.as_secs_f64());
        LifecycleSample {
            trigger,
            taken_at,
            uptime_seconds,
            self_memory,
            active_sessions,
        }
    }

    /// 记录采集时刻并算出读取时限。
    fn start(&self) -> (SystemTime, Instant) {
        let started = Instant::now();
        let taken_at = SystemTime::now();
        // 时限溢出只可能来自不现实的巨大配置；此时退化为不给读取留时间。
        (
            taken_at,
            started.checked_add(self.collect_timeout).unwrap_or(started),
        )
    }

    /// 到达时限后不再执行读取，直接让该项缺席；未超时时读取结果原样返回。
    fn read_before<T>(&self, deadline: Instant, read: impl FnOnce() -> Option<T>) -> Option<T> {
        if Instant::now() >= deadline {
            None
        } else {
            read()
        }
    }
}

/// 下一个样本序号：从 1 起递增，达到上限后保持不变，不回绕到 0。
pub(crate) fn next_sequence(current: u64) -> u64 {
    current.saturating_add(1)
}

fn take_sequence(sequence: &AtomicU64) -> u64 {
    let mut current = sequence.load(Ordering::Relaxed);
    loop {
        let next = next_sequence(current);
        match sequence.compare_exchange_weak(current, next, Ordering::Relaxed, Ordering::Relaxed) {
            Ok(_) => return next,
            Err(actual) => current = actual,
        }
    }
}

fn plausible(value: u64) -> Option<u64> {
    (value <= PLAUSIBLE_LIMIT).then_some(value)
}

/// 收窄自身进程内存：必需的计数超出合理范围时整项缺席，可选的计数超出时单独缺席。
fn narrow_memory(memory: SelfMemory) -> Option<SelfMemory> {
    Some(SelfMemory {
        resident: plausible(memory.resident)?,
        virtual_size: plausible(memory.virtual_size)?,
        resident_peak: memory.resident_peak.and_then(plausible),
        data: memory.data.and_then(plausible),
        faults_minor: memory.faults_minor.and_then(plausible),
        faults_major: memory.faults_major.and_then(plausible),
        faults_total: memory.faults_total.and_then(plausible),
    })
}

/// 收窄宿主机内存，规则同 `narrow_memory`。
fn narrow_host(host: HostMemory) -> Option<HostMemory> {
    Some(HostMemory {
        total: plausible(host.total)?,
        available: plausible(host.available)?,
        swap_total: host.swap_total.and_then(plausible),
        swap_free: host.swap_free.and_then(plausible),
    })
}

#[cfg(test)]
#[path = "../tests/unit/collector/tests.rs"]
mod tests;
