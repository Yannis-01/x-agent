//! 采样任务的单元测试：panic 重建与停用策略、边界点采集 panic、退役等待。期望值来自变更 design.md「Test Design」。

use crate::collector::MemoryCollector;
use crate::collector::reader::SelfMemoryReader;
use crate::plugin::task::{LoopExit, collect_boundary, run_sampling_loop, wait_for_export};
use crate::store::{MemorySampleStore, SamplingStatus};
use lightweight_memory_monitor_contracts::{LifecycleTrigger, ReadError, SelfMemory};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant, SystemTime};

fn memory() -> SelfMemory {
    SelfMemory {
        resident: 4096,
        virtual_size: 8192,
        resident_peak: None,
        data: None,
        faults_minor: None,
        faults_major: None,
        faults_total: None,
    }
}

/// 前几次读取 panic、之后返回固定数据的读取器。
struct FlakyReader {
    panics: usize,
    calls: Arc<AtomicUsize>,
}

impl SelfMemoryReader for FlakyReader {
    fn read(&self) -> Result<SelfMemory, ReadError> {
        let call = self.calls.fetch_add(1, Ordering::SeqCst);
        if call < self.panics {
            panic!("planned panic in the self-memory reader");
        }
        Ok(memory())
    }

    fn process_start_time(&self) -> Result<SystemTime, ReadError> {
        Ok(SystemTime::UNIX_EPOCH)
    }
}

struct NoSessions;

impl crate::collector::ActiveSessions for NoSessions {
    fn count(&self) -> Option<u64> {
        None
    }
}

fn collector(panics: usize, calls: &Arc<AtomicUsize>) -> Arc<MemoryCollector> {
    Arc::new(MemoryCollector::new(
        Box::new(FlakyReader {
            panics,
            calls: Arc::clone(calls),
        }),
        None,
        Box::new(NoSessions),
        Duration::from_secs(1),
    ))
}

async fn with_timeout<F: Future>(future: F) -> F::Output {
    tokio::time::timeout(Duration::from_secs(5), future)
        .await
        .expect("the sampling loop did not finish in time")
}

/// UT for the first panic
/// # Brief
/// Let the first periodic collection panic; the loop keeps running and stores the next sample.
#[tokio::test]
async fn ut_single_panic_is_rebuilt() {
    let calls = Arc::new(AtomicUsize::new(0));
    let collector = collector(1, &calls);
    let store = MemorySampleStore::new();
    let stop = {
        let store = store.clone();
        async move {
            while store.latest().is_none() {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        }
    };
    let exit = with_timeout(run_sampling_loop(
        collector,
        store.writer(),
        Duration::from_millis(1),
        stop,
    ))
    .await;
    assert_eq!(LoopExit::Stopped, exit);
    assert!(store.latest().is_some());
    // 停止后状态回到未启用；采样没有被停用。
    assert_eq!(SamplingStatus::Inactive, store.sampling_status());
    assert!(calls.load(Ordering::SeqCst) >= 2);
}

/// UT for the second panic
/// # Brief
/// Let every periodic collection panic; the loop disables sampling after the second one.
#[tokio::test]
async fn ut_second_panic_disables_sampling() {
    let calls = Arc::new(AtomicUsize::new(0));
    let collector = collector(usize::MAX, &calls);
    let store = MemorySampleStore::new();
    let exit = with_timeout(run_sampling_loop(
        collector,
        store.writer(),
        Duration::from_millis(1),
        std::future::pending(),
    ))
    .await;
    assert_eq!(LoopExit::Disabled, exit);
    assert_eq!(SamplingStatus::Disabled, store.sampling_status());
    // 第一次 panic 后重建，第二次 panic 后停用：读取器恰好被调用两次。
    assert_eq!(2, calls.load(Ordering::SeqCst));
    assert!(store.latest().is_none());
}

/// UT for a panic during a boundary collection
/// # Brief
/// Collect a boundary with a reader that always panics; the boundary is absent.
#[tokio::test]
async fn ut_boundary_panic_leaves_boundary_absent() {
    let calls = Arc::new(AtomicUsize::new(0));
    let collector = collector(usize::MAX, &calls);
    let sample = collect_boundary(&collector, LifecycleTrigger::Startup).await;
    assert_eq!(None, sample);
}

/// UT for the retirement wait
/// # Brief
/// Without any collection there is no wait; with one, the wait gives up at the limit and succeeds once notified.
#[tokio::test]
async fn ut_wait_for_export_gives_up_at_the_limit() {
    let store = MemorySampleStore::new();
    let started = Instant::now();
    assert!(!wait_for_export(&store, Duration::from_secs(5)).await);
    assert!(started.elapsed() < Duration::from_secs(1));

    store.mark_collected();
    let started = Instant::now();
    assert!(!wait_for_export(&store, Duration::from_millis(50)).await);
    assert!(started.elapsed() >= Duration::from_millis(40));

    let notifier = store.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(10)).await;
        notifier.notify_shutdown_exported();
    });
    assert!(wait_for_export(&store, Duration::from_secs(5)).await);
}
