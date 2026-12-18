//! 样本存储的单元测试：序列锁单元的读写、时间段查询、有界环与边界点的待导出标记。
//! 期望值来自变更 design.md「Test Design」的映射表。

use crate::store::{MemorySampleStore, SampleWriter};
use lightweight_memory_monitor_contracts::{
    HostMemory, LifecycleSample, LifecycleTrigger, MemorySample, SampleRange, SelfMemory,
};
use std::time::{Duration, SystemTime};

/// 纪元之后第 `seconds` 秒。
fn at(seconds: u64) -> SystemTime {
    SystemTime::UNIX_EPOCH + Duration::from_secs(seconds)
}

/// 一条只有序号和采集时刻的周期样本。
fn sample(seq: u64, taken_at: SystemTime) -> MemorySample {
    MemorySample {
        seq,
        taken_at,
        self_memory: None,
        host: None,
        active_sessions: None,
        incomplete: true,
    }
}

/// 一条边界点样本。
fn lifecycle(trigger: LifecycleTrigger, taken_at: SystemTime) -> LifecycleSample {
    LifecycleSample {
        trigger,
        taken_at,
        uptime_seconds: Some(1.5),
        self_memory: None,
        active_sessions: Some(2),
    }
}

/// 足够远的终点（2100 年），用来覆盖全部测试样本。
const FAR_FUTURE: u64 = 4_102_444_800;

/// 覆盖全部测试样本的查询范围。
fn everything() -> SampleRange {
    SampleRange {
        start: SystemTime::UNIX_EPOCH,
        end: at(FAR_FUTURE),
    }
}

fn written(count: u64) -> (MemorySampleStore, SampleWriter) {
    let store = MemorySampleStore::new();
    let writer = store.writer();
    for seq in 1..=count {
        writer.push_periodic(sample(seq, at(seq * 10)));
    }
    (store.clone(), writer)
}

/// UT for the latest sample
/// # Brief
/// Push two samples; the latest one has the highest sequence number.
#[test]
fn ut_latest_returns_highest_sequence() {
    assert_eq!(None, MemorySampleStore::new().latest());
    let (store, _writer) = written(2);
    assert_eq!(
        2,
        store.latest().map(|sample| sample.seq).unwrap_or_default()
    );
}

/// UT for the range query
/// # Brief
/// Push samples taken at 10 s, 20 s and 30 s; a range keeps only the samples inside it, in order.
#[test]
fn ut_recent_filters_by_range_and_sorts() {
    let (store, _writer) = written(3);
    let seqs = |range: SampleRange| -> Vec<u64> {
        store
            .recent(range)
            .into_iter()
            .map(|sample| sample.seq)
            .collect()
    };
    assert_eq!(
        [2, 3],
        seqs(SampleRange {
            start: at(15),
            end: at(35)
        })
        .as_slice()
    );
    assert_eq!([1, 2, 3], seqs(everything()).as_slice());
}

/// UT for an inverted or empty range
/// # Brief
/// Query a range whose start is not before its end; nothing is returned.
#[test]
fn ut_recent_rejects_inverted_range_as_empty() {
    let (store, _writer) = written(3);
    assert!(
        store
            .recent(SampleRange {
                start: at(30),
                end: at(10)
            })
            .is_empty()
    );
    assert!(
        store
            .recent(SampleRange {
                start: at(10),
                end: at(10)
            })
            .is_empty()
    );
}

/// UT for the bounded history
/// # Brief
/// Push 121 samples; only the latest 120 remain.
#[test]
fn ut_ring_overwrites_oldest_beyond_capacity() {
    let (store, _writer) = written(121);
    let recent = store.recent(everything());
    assert_eq!(120, recent.len());
    assert_eq!(
        2,
        recent.first().map(|sample| sample.seq).unwrap_or_default()
    );
    assert_eq!(
        121,
        recent.last().map(|sample| sample.seq).unwrap_or_default()
    );
}

/// UT for every sample field
/// # Brief
/// Push a complete sample and a pre-epoch sample; every field survives the round trip.
#[test]
fn ut_cells_keep_every_sample_field() {
    let store = MemorySampleStore::new();
    let writer = store.writer();
    let complete = MemorySample {
        seq: 7,
        taken_at: at(100) + Duration::from_millis(500),
        self_memory: Some(SelfMemory {
            resident: 4096,
            virtual_size: 8192,
            resident_peak: Some(4608),
            data: Some(1024),
            faults_minor: Some(5),
            faults_major: Some(1),
            faults_total: Some(6),
        }),
        host: Some(HostMemory {
            total: 100,
            available: 60,
            swap_total: Some(20),
            swap_free: Some(15),
        }),
        active_sessions: Some(3),
        incomplete: false,
    };
    writer.push_periodic(complete.clone());
    assert_eq!(Some(complete), store.latest());
    let before_epoch = sample(8, SystemTime::UNIX_EPOCH - Duration::from_secs(5));
    writer.push_periodic(before_epoch.clone());
    assert_eq!(
        Some(before_epoch.taken_at),
        store.latest().map(|sample| sample.taken_at)
    );
}

/// UT for the lifecycle cells
/// # Brief
/// Push one boundary sample per trigger; each trigger returns its own sample.
#[test]
fn ut_lifecycle_cells_keep_one_sample_per_trigger() {
    let store = MemorySampleStore::new();
    let writer = store.writer();
    writer.push_lifecycle(lifecycle(LifecycleTrigger::Startup, at(1)));
    writer.push_lifecycle(lifecycle(LifecycleTrigger::Shutdown, at(2)));
    assert_eq!(
        Some(at(1)),
        store
            .lifecycle(LifecycleTrigger::Startup)
            .map(|sample| sample.taken_at)
    );
    assert_eq!(
        Some(at(2)),
        store
            .lifecycle(LifecycleTrigger::Shutdown)
            .map(|sample| sample.taken_at)
    );
}

/// UT for the pending-export flag of a boundary sample
/// # Brief
/// Reading a boundary sample does not clear its flag; clearing it succeeds exactly once.
#[test]
fn ut_pending_boundary_is_cleared_only_by_the_callback() {
    let store = MemorySampleStore::new();
    assert_eq!(None, store.pending(LifecycleTrigger::Startup));
    store
        .writer()
        .push_lifecycle(lifecycle(LifecycleTrigger::Startup, at(1)));
    assert!(store.lifecycle(LifecycleTrigger::Startup).is_some());
    assert!(store.pending(LifecycleTrigger::Startup).is_some());
    assert!(store.clear_pending(LifecycleTrigger::Startup));
    assert!(!store.clear_pending(LifecycleTrigger::Startup));
    assert_eq!(None, store.pending(LifecycleTrigger::Startup));
    // 清掉待导出标记不影响诊断方读取该边界点。
    assert!(store.lifecycle(LifecycleTrigger::Startup).is_some());
}
