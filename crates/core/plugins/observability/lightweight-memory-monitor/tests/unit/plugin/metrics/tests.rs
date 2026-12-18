//! 指标回调的单元测试：用记录型的观察接口核对提交的数据点，不需要 Meter。
//! 期望值来自变更 design.md「Test Design」的映射表。

use crate::plugin::metrics::{self, LifecycleMetric};
use crate::store::MemorySampleStore;
use core_runtime_services::LaunchMode;
use lightweight_memory_monitor_contracts::{
    HostMemory, LifecycleSample, LifecycleTrigger, MemorySample, SelfMemory,
};
use observability_service_contracts::{CurrentValue, ObserveError, ValueObserver};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

/// 记录每次提交的数值与维度文本。
struct Recording(Vec<(CurrentValue, Vec<String>)>);

impl ValueObserver for Recording {
    fn observe(
        &mut self,
        value: CurrentValue,
        dimensions: &[observability_service_contracts::AttributeValue],
    ) -> Result<(), ObserveError> {
        self.0.push((
            value,
            dimensions
                .iter()
                .map(|value| match value {
                    observability_service_contracts::AttributeValue::Text(text) => text.to_string(),
                })
                .collect(),
        ));
        Ok(())
    }
}

fn memory() -> SelfMemory {
    SelfMemory {
        resident: 4096,
        virtual_size: 8192,
        resident_peak: Some(4608),
        data: Some(1024),
        faults_minor: Some(5),
        faults_major: Some(1),
        faults_total: Some(6),
    }
}

fn store_with(sample: MemorySample) -> MemorySampleStore {
    let store = MemorySampleStore::new();
    store.writer().push_periodic(sample);
    store
}

fn sample(memory: Option<SelfMemory>, sessions: Option<u64>) -> MemorySample {
    MemorySample {
        seq: 1,
        taken_at: SystemTime::now(),
        self_memory: memory,
        host: Some(HostMemory {
            total: 100,
            available: 60,
            swap_total: None,
            swap_free: None,
        }),
        active_sessions: sessions,
        incomplete: false,
    }
}

fn lifecycle(trigger: LifecycleTrigger, seconds: f64) -> LifecycleSample {
    LifecycleSample {
        trigger,
        taken_at: SystemTime::now(),
        uptime_seconds: Some(seconds),
        self_memory: Some(memory()),
        active_sessions: Some(2),
    }
}

/// 运行一个回调并返回它提交的点。
fn run(
    callback: observability_service_contracts::CurrentValueCallback,
) -> Vec<(CurrentValue, Vec<String>)> {
    let mut recording = Recording(Vec::new());
    callback(&mut recording).unwrap();
    recording.0
}

fn values(points: &[(CurrentValue, Vec<String>)]) -> Vec<CurrentValue> {
    points.iter().map(|(value, _)| *value).collect()
}

/// UT for a sample without session data
/// # Brief
/// Read a sample whose session count is absent; the session callback submits nothing, memory submits three points.
#[test]
fn ut_missing_sample_fields_produce_no_points() {
    let store = store_with(sample(Some(memory()), None));
    let sessions = run(metrics::sessions_callback(store.clone(), "server"));
    assert!(sessions.is_empty());
    let bytes = run(metrics::bytes_callback(store, "server"));
    assert_eq!(
        [
            CurrentValue::U64(4096),
            CurrentValue::U64(4608),
            CurrentValue::U64(8192)
        ],
        values(&bytes).as_slice()
    );
}

/// UT for the aggregated page-fault point
/// # Brief
/// Read a sample with minor 5, major 1 and total 6; one point with value 6 is submitted.
#[test]
fn ut_fault_total_is_exported_as_one_point() {
    let store = store_with(sample(Some(memory()), Some(3)));
    let faults = run(metrics::faults_callback(store, "server"));
    assert_eq!([CurrentValue::U64(6)], values(&faults).as_slice());
    assert_eq!(
        [vec!["rust".to_owned(), "server".to_owned()]],
        faults
            .iter()
            .map(|(_, dimensions)| dimensions.clone())
            .collect::<Vec<_>>()
            .as_slice()
    );
}

/// UT for the dimension order of the memory points
/// # Brief
/// Check that every memory point carries memory type, runtime and role in the registered order.
#[test]
fn ut_memory_points_carry_registered_dimensions() {
    let store = store_with(sample(Some(memory()), Some(3)));
    let bytes = run(metrics::bytes_callback(store, "headless"));
    assert_eq!(
        [
            vec!["rss".to_owned(), "rust".to_owned(), "headless".to_owned()],
            vec![
                "peak_rss".to_owned(),
                "rust".to_owned(),
                "headless".to_owned()
            ],
            vec![
                "virtual".to_owned(),
                "rust".to_owned(),
                "headless".to_owned()
            ],
        ],
        bytes
            .iter()
            .map(|(_, dimensions)| dimensions.clone())
            .collect::<Vec<_>>()
            .as_slice()
    );
}

/// UT for a sample that does not exist yet
/// # Brief
/// Run the periodic callbacks on an empty store; nothing is submitted.
#[test]
fn ut_no_points_before_the_first_sample() {
    let store = MemorySampleStore::new();
    assert!(run(metrics::bytes_callback(store.clone(), "server")).is_empty());
    assert!(run(metrics::sessions_callback(store.clone(), "server")).is_empty());
    assert!(run(metrics::faults_callback(store, "server")).is_empty());
}

/// UT for the role attribute
/// # Brief
/// Map both launch modes to the registered role values.
#[test]
fn ut_role_follows_the_launch_mode() {
    assert_eq!("headless", metrics::role_for(LaunchMode::NonInteractiveCli));
    assert_eq!("server", metrics::role_for(LaunchMode::Interactive));
}

/// 四项边界点指标的回调，顺序为内存、活跃会话数、缺页次数、运行时长。
fn lifecycle_callbacks(
    store: &MemorySampleStore,
) -> Vec<observability_service_contracts::CurrentValueCallback> {
    [
        LifecycleMetric::Bytes,
        LifecycleMetric::Sessions,
        LifecycleMetric::Faults,
        LifecycleMetric::Uptime,
    ]
    .into_iter()
    .map(|metric| metrics::lifecycle_callback(store.clone(), "server", metric))
    .collect()
}

/// UT for exporting a boundary sample once
/// # Brief
/// Push a startup sample and run the four lifecycle callbacks twice; only the first pass submits points.
#[test]
fn ut_boundary_points_are_submitted_until_consumed() {
    let store = MemorySampleStore::new();
    store
        .writer()
        .push_lifecycle(lifecycle(LifecycleTrigger::Startup, 1.5));
    let first: Vec<usize> = lifecycle_callbacks(&store)
        .iter()
        .map(|callback| run(Arc::clone(callback)).len())
        .collect();
    assert_eq!([3, 1, 1, 1], first.as_slice());
    let second: Vec<usize> = lifecycle_callbacks(&store)
        .iter()
        .map(|callback| run(Arc::clone(callback)).len())
        .collect();
    assert_eq!([0, 0, 0, 0], second.as_slice());
    // 诊断方仍然能读到这个边界点。
    assert!(store.lifecycle(LifecycleTrigger::Startup).is_some());
    assert!(store.is_collected());
}

/// UT for the trigger and uptime of a boundary point
/// # Brief
/// Check the dimensions of a shutdown boundary point and that the uptime is a floating-point value.
#[test]
fn ut_boundary_points_carry_the_trigger_and_uptime() {
    let store = MemorySampleStore::new();
    store
        .writer()
        .push_lifecycle(lifecycle(LifecycleTrigger::Shutdown, 3600.5));
    let uptime = run(metrics::lifecycle_callback(
        store,
        "server",
        LifecycleMetric::Uptime,
    ));
    assert_eq!([CurrentValue::F64(3600.5)], values(&uptime).as_slice());
    assert_eq!(
        [vec![
            "rust".to_owned(),
            "server".to_owned(),
            "shutdown".to_owned()
        ]],
        uptime
            .iter()
            .map(|(_, dimensions)| dimensions.clone())
            .collect::<Vec<_>>()
            .as_slice()
    );
}

/// UT for the export notification of the shutdown boundary
/// # Brief
/// The shutdown boundary counts as exported only after all four callbacks have run.
#[tokio::test]
async fn ut_shutdown_export_completes_after_every_callback() {
    let store = MemorySampleStore::new();
    store
        .writer()
        .push_lifecycle(lifecycle(LifecycleTrigger::Shutdown, 2.0));
    let callbacks = lifecycle_callbacks(&store);
    for callback in &callbacks[..3] {
        run(Arc::clone(callback));
    }
    assert!(!store.is_shutdown_exported());
    run(Arc::clone(&callbacks[3]));
    assert!(store.is_shutdown_exported());
    // 等待者在通知之后立即返回。
    tokio::time::timeout(Duration::from_secs(1), store.wait_shutdown_exported())
        .await
        .unwrap();
}
