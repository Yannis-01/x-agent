//! 采集编排的单元测试：用固定数据的读取器替身核对单项缺席、不完整标记、数值上限与耗时上限。
//! 期望值来自变更 design.md「Test Design」的映射表。

use crate::collector::reader::{HostMemoryReader, SelfMemoryReader};
use crate::collector::{ActiveSessions, MemoryCollector};
use lightweight_memory_monitor_contracts::{HostMemory, LifecycleTrigger, ReadError, SelfMemory};
use std::time::{Duration, SystemTime};

/// 自身进程内存的替身：返回固定结果，可选地先休眠。
struct FakeSelf {
    memory: Result<SelfMemory, ReadError>,
    start: Result<SystemTime, ReadError>,
    delay: Option<Duration>,
}

impl SelfMemoryReader for FakeSelf {
    fn read(&self) -> Result<SelfMemory, ReadError> {
        if let Some(delay) = self.delay {
            std::thread::sleep(delay);
        }
        self.memory.clone()
    }

    fn process_start_time(&self) -> Result<SystemTime, ReadError> {
        self.start
    }
}

/// 宿主机内存的替身：返回固定结果。
struct FakeHost(Result<HostMemory, ReadError>);

impl HostMemoryReader for FakeHost {
    fn read(&self) -> Result<HostMemory, ReadError> {
        self.0.clone()
    }
}

/// 活跃会话数的替身：`None` 表示来源不可用。
struct FakeSessions(Option<u64>);

impl ActiveSessions for FakeSessions {
    fn count(&self) -> Option<u64> {
        self.0
    }
}

/// 一份固定的自身进程内存：次要缺页 5、重要缺页 1、汇总 6。
fn memory(resident: u64) -> SelfMemory {
    SelfMemory {
        resident,
        virtual_size: 8192,
        resident_peak: Some(4608),
        data: Some(1024),
        faults_minor: Some(5),
        faults_major: Some(1),
        faults_total: Some(6),
    }
}

fn host() -> HostMemory {
    HostMemory {
        total: 4096,
        available: 1024,
        swap_total: None,
        swap_free: None,
    }
}

/// 构造采集器：`host` 为 `None` 表示关闭宿主机内存采集，`sessions` 为 `None` 表示来源不可用。
fn collector(
    self_memory: Result<SelfMemory, ReadError>,
    host: Option<Result<HostMemory, ReadError>>,
    sessions: Option<u64>,
    timeout: Duration,
) -> MemoryCollector {
    let host_reader = host.map(|result| Box::new(FakeHost(result)) as Box<dyn HostMemoryReader>);
    MemoryCollector::new(
        Box::new(FakeSelf {
            memory: self_memory,
            start: Ok(SystemTime::UNIX_EPOCH),
            delay: None,
        }),
        host_reader,
        Box::new(FakeSessions(sessions)),
        timeout,
    )
}

/// UT for a failed self-memory read
/// # Brief
/// Let the self-memory reader fail while the host reader succeeds; only the failed item is absent.
#[test]
fn ut_collect_marks_missing_items_incomplete() {
    let sample = collector(
        Err(ReadError::Unavailable),
        Some(Ok(host())),
        Some(3),
        Duration::from_secs(1),
    )
    .collect();
    assert_eq!(None, sample.self_memory);
    assert_eq!(Some(host()), sample.host);
    assert_eq!(Some(3), sample.active_sessions);
    assert!(sample.incomplete);
}

/// UT for an unavailable session source
/// # Brief
/// Let the session source be unavailable while both readers succeed; the sample is incomplete.
#[test]
fn ut_active_sessions_unavailable_marks_incomplete() {
    let sample = collector(
        Ok(memory(4096)),
        Some(Ok(host())),
        None,
        Duration::from_secs(1),
    )
    .collect();
    assert_eq!(Some(memory(4096)), sample.self_memory);
    assert_eq!(Some(host()), sample.host);
    assert_eq!(None, sample.active_sessions);
    assert!(sample.incomplete);
}

/// UT for a complete sample
/// # Brief
/// Let every source succeed; the sample is complete and carries every item.
#[test]
fn ut_complete_sample_is_not_incomplete() {
    let sample = collector(
        Ok(memory(4096)),
        Some(Ok(host())),
        Some(0),
        Duration::from_secs(1),
    )
    .collect();
    assert_eq!(Some(memory(4096)), sample.self_memory);
    assert_eq!(Some(host()), sample.host);
    assert_eq!(Some(0), sample.active_sessions);
    assert!(!sample.incomplete);
}

/// UT for a disabled host-memory read
/// # Brief
/// Disable host memory; the sample has no host item and is not incomplete because of it.
#[test]
fn ut_collect_skips_host_when_disabled() {
    let sample = collector(Ok(memory(4096)), None, Some(3), Duration::from_secs(1)).collect();
    assert_eq!(None, sample.host);
    assert_eq!(Some(memory(4096)), sample.self_memory);
    assert!(!sample.incomplete);
}

/// UT for the plausible-value limit
/// # Brief
/// Read a resident size above 2^60; the self-memory item is absent.
#[test]
fn ut_values_above_limit_are_absent() {
    let sample = collector(
        Ok(memory((1 << 60) + 1)),
        Some(Ok(host())),
        Some(3),
        Duration::from_secs(1),
    )
    .collect();
    assert_eq!(None, sample.self_memory);
    assert_eq!(Some(host()), sample.host);
}

/// UT for the limit boundaries and zero
/// # Brief
/// Read resident sizes 0 and exactly 2^60; both are accepted, and an oversized optional field is dropped alone.
#[test]
fn ut_zero_and_max_values_follow_the_limit() {
    let zero = collector(Ok(memory(0)), None, Some(3), Duration::from_secs(1)).collect();
    assert_eq!(Some(0), zero.self_memory.map(|memory| memory.resident));
    let limit = collector(Ok(memory(1 << 60)), None, Some(3), Duration::from_secs(1)).collect();
    assert_eq!(
        Some(1 << 60),
        limit.self_memory.map(|memory| memory.resident)
    );
    let mut oversized_peak = memory(4096);
    oversized_peak.resident_peak = Some((1 << 60) + 1);
    let sample = collector(
        Ok(oversized_peak.clone()),
        None,
        Some(3),
        Duration::from_secs(1),
    )
    .collect();
    assert_eq!(
        Some(4096),
        sample.self_memory.as_ref().map(|memory| memory.resident)
    );
    assert_eq!(
        None,
        sample.self_memory.and_then(|memory| memory.resident_peak)
    );
    oversized_peak.resident_peak = Some(1 << 60);
    let sample = collector(Ok(oversized_peak), None, Some(3), Duration::from_secs(1)).collect();
    assert_eq!(
        Some(1 << 60),
        sample.self_memory.and_then(|memory| memory.resident_peak)
    );
}

/// UT for the collection deadline
/// # Brief
/// Let the self-memory read take 20 ms with a 1 ms limit; the items read after it are absent.
#[test]
fn ut_items_after_deadline_are_absent() {
    let collector = MemoryCollector::new(
        Box::new(FakeSelf {
            memory: Ok(memory(4096)),
            start: Ok(SystemTime::UNIX_EPOCH),
            delay: Some(Duration::from_millis(20)),
        }),
        Some(Box::new(FakeHost(Ok(host()))) as Box<dyn HostMemoryReader>),
        Box::new(FakeSessions(Some(3))),
        Duration::from_millis(1),
    );
    let sample = collector.collect();
    assert_eq!(Some(memory(4096)), sample.self_memory);
    assert_eq!(None, sample.host);
    assert_eq!(None, sample.active_sessions);
    assert!(sample.incomplete);
}

/// UT for a zero deadline
/// # Brief
/// Set the limit to zero; no item is read.
#[test]
fn ut_zero_deadline_leaves_every_item_absent() {
    let sample = collector(Ok(memory(4096)), Some(Ok(host())), Some(3), Duration::ZERO).collect();
    assert_eq!(None, sample.self_memory);
    assert_eq!(None, sample.host);
    assert_eq!(None, sample.active_sessions);
    assert!(sample.incomplete);
}

/// UT for the sequence counter
/// # Brief
/// Collect three samples; the sequence numbers are 1, 2 and 3.
#[test]
fn ut_sequence_increments_per_sample() {
    let collector = collector(Ok(memory(4096)), None, Some(3), Duration::from_secs(1));
    assert_eq!(
        [1, 2, 3],
        [
            collector.collect().seq,
            collector.collect().seq,
            collector.collect().seq
        ]
    );
}

/// UT for the sequence counter at its maximum
/// # Brief
/// Advance the counter to `u64::MAX`; it stays there instead of wrapping to zero.
#[test]
fn ut_seq_saturates_at_max() {
    assert_eq!(u64::MAX, crate::collector::next_sequence(u64::MAX));
    assert_eq!(41, crate::collector::next_sequence(40));
}

/// UT for an unknown process start time
/// # Brief
/// Let the process start time be unavailable; the uptime is absent and the memory is kept.
#[test]
fn ut_lifecycle_uptime_absent_when_start_unknown_or_in_future() {
    let unknown = MemoryCollector::new(
        Box::new(FakeSelf {
            memory: Ok(memory(4096)),
            start: Err(ReadError::Unavailable),
            delay: None,
        }),
        Some(Box::new(FakeHost(Ok(host()))) as Box<dyn HostMemoryReader>),
        Box::new(FakeSessions(Some(3))),
        Duration::from_secs(1),
    );
    let sample = unknown.collect_lifecycle(LifecycleTrigger::Startup);
    assert_eq!(None, sample.uptime_seconds);
    assert_eq!(Some(memory(4096)), sample.self_memory);
    let future = MemoryCollector::new(
        Box::new(FakeSelf {
            memory: Ok(memory(4096)),
            start: Ok(SystemTime::now() + Duration::from_secs(3600)),
            delay: None,
        }),
        None,
        Box::new(FakeSessions(Some(3))),
        Duration::from_secs(1),
    );
    assert_eq!(
        None,
        future
            .collect_lifecycle(LifecycleTrigger::Startup)
            .uptime_seconds
    );
}

/// UT for a known process start time
/// # Brief
/// Let the process have started ten seconds ago; the lifecycle sample reports an uptime in [10, 11).
#[test]
fn ut_lifecycle_reports_uptime_without_host_memory() {
    let collector = MemoryCollector::new(
        Box::new(FakeSelf {
            memory: Ok(memory(4096)),
            start: Ok(SystemTime::now() - Duration::from_secs(10)),
            delay: None,
        }),
        Some(Box::new(FakeHost(Ok(host()))) as Box<dyn HostMemoryReader>),
        Box::new(FakeSessions(Some(3))),
        Duration::from_secs(1),
    );
    let sample = collector.collect_lifecycle(LifecycleTrigger::Shutdown);
    assert!(
        sample
            .uptime_seconds
            .is_some_and(|uptime| (10.0..11.0).contains(&uptime))
    );
    assert_eq!(Some(memory(4096)), sample.self_memory);
    assert_eq!(Some(3), sample.active_sessions);
}
