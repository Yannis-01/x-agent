//! 经公开的样本存储 API 验证查询与保留规则；期望值来自变更 design.md「Test Design」的映射表。

use codeagent_plugin_lightweight_memory_monitor::{MemorySampleStore, SampleWriter};
use lightweight_memory_monitor_contracts::services::MemorySamplingService;
use lightweight_memory_monitor_contracts::{
    LifecycleSample, LifecycleTrigger, MemorySample, SampleRange,
};
use std::time::{Duration, SystemTime};

/// 纪元之后第 `seconds` 秒。
fn at(seconds: u64) -> SystemTime {
    SystemTime::UNIX_EPOCH + Duration::from_secs(seconds)
}

/// 一条只有序号和采集时刻的周期样本。
fn sample(seq: u64, seconds: u64) -> MemorySample {
    MemorySample {
        seq,
        taken_at: at(seconds),
        self_memory: None,
        host: None,
        active_sessions: None,
        incomplete: true,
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

/// SDV for an empty store
/// # Brief
/// Query a store that has not received a sample.
#[test]
fn sdv_latest_is_empty_before_any_sample() {
    assert_eq!(None, MemorySampleStore::new().latest());
}

/// SDV for the latest sample through the service trait
/// # Brief
/// Push two samples and query the latest one through `MemorySamplingService`.
#[test]
fn sdv_latest_returns_highest_sequence() {
    let store = MemorySampleStore::new();
    let writer: SampleWriter = store.writer();
    writer.push_periodic(sample(1, 10));
    writer.push_periodic(sample(2, 20));
    let service = MemorySamplingService::new(store.clone());
    assert_eq!(Some(2), service.latest().map(|sample| sample.seq));
    drop(writer);
    assert_eq!(Some(2), service.latest().map(|sample| sample.seq));
}

/// SDV for the range query
/// # Brief
/// Push samples taken at 10 s, 20 s and 30 s; a query from 15 s to 35 s returns the last two in order.
#[test]
fn sdv_recent_returns_samples_inside_range_in_sequence_order() {
    let store = MemorySampleStore::new();
    let writer = store.writer();
    for (seq, seconds) in [(1, 10), (2, 20), (3, 30)] {
        writer.push_periodic(sample(seq, seconds));
    }
    let seqs: Vec<u64> = store
        .recent(SampleRange {
            start: at(15),
            end: at(35),
        })
        .into_iter()
        .map(|sample| sample.seq)
        .collect();
    assert_eq!([2, 3], seqs.as_slice());
}

/// SDV for an inverted range
/// # Brief
/// Query from 30 s to 10 s; nothing is returned.
#[test]
fn sdv_recent_rejects_inverted_range_as_empty() {
    let store = MemorySampleStore::new();
    store.writer().push_periodic(sample(1, 20));
    assert!(
        store
            .recent(SampleRange {
                start: at(30),
                end: at(10)
            })
            .is_empty()
    );
}

/// SDV for the range endpoints
/// # Brief
/// Push samples taken at 10 s and 20 s; the range from 10 s to 20 s contains only the first one.
#[test]
fn sdv_recent_range_is_start_inclusive_end_exclusive() {
    let store = MemorySampleStore::new();
    let writer = store.writer();
    writer.push_periodic(sample(1, 10));
    writer.push_periodic(sample(2, 20));
    let seqs: Vec<u64> = store
        .recent(SampleRange {
            start: at(10),
            end: at(20),
        })
        .into_iter()
        .map(|sample| sample.seq)
        .collect();
    assert_eq!([1], seqs.as_slice());
}

/// SDV for the boundary samples
/// # Brief
/// Both triggers are empty until a startup sample is pushed.
#[test]
fn sdv_lifecycle_is_empty_until_collected() {
    let store = MemorySampleStore::new();
    let service = MemorySamplingService::new(store.clone());
    assert_eq!(None, service.lifecycle(LifecycleTrigger::Startup));
    assert_eq!(None, service.lifecycle(LifecycleTrigger::Shutdown));
    store.writer().push_lifecycle(LifecycleSample {
        trigger: LifecycleTrigger::Startup,
        taken_at: at(1),
        uptime_seconds: None,
        self_memory: None,
        active_sessions: None,
    });
    assert_eq!(
        Some(LifecycleTrigger::Startup),
        service
            .lifecycle(LifecycleTrigger::Startup)
            .map(|sample| sample.trigger)
    );
    assert_eq!(None, service.lifecycle(LifecycleTrigger::Shutdown));
}

/// SDV for the bounded history
/// # Brief
/// Push 121 samples; a query over all time returns the latest 120.
#[test]
fn sdv_history_keeps_only_the_latest_120_samples() {
    let store = MemorySampleStore::new();
    let writer = store.writer();
    for seq in 1..=121 {
        writer.push_periodic(sample(seq, seq));
    }
    let recent = store.recent(everything());
    assert_eq!(120, recent.len());
    assert_eq!(
        2,
        recent.first().map(|sample| sample.seq).unwrap_or_default()
    );
}
