//! 采样器的单元测试：CPU 百分比基准、立即采样与停止语义。

use crate::sampler::{SampleData, cpu_pct, start};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// UT for the missing basis
/// # Brief
/// Compute the percentage without a previous sample; the first value is zero.
#[test]
fn ut_cpu_pct_without_basis_is_zero() {
    let now = (Duration::from_millis(500), Instant::now());
    assert_eq!(0, cpu_pct(None, now));
}

/// UT for the floor and the range
/// # Brief
/// Compute 20 percent exactly, a fractional value below it, and a value above the cap.
#[test]
fn ut_cpu_pct_floors_and_caps() {
    let wall = Duration::from_millis(1000);
    let prev_wall = Instant::now();
    let now_wall = prev_wall + wall;
    let prev = Duration::from_millis(100);
    assert_eq!(20, cpu_pct(Some((prev, prev_wall)), (Duration::from_millis(300), now_wall)));
    // 150 ms CPU over 1000 ms wall is 15 percent.
    assert_eq!(15, cpu_pct(Some((prev, prev_wall)), (Duration::from_millis(250), now_wall)));
    // 19.6 percent floors to 19.
    assert_eq!(19, cpu_pct(Some((prev, prev_wall)), (Duration::from_millis(296), now_wall)));
    // 200 percent caps to 100.
    assert_eq!(100, cpu_pct(Some((prev, prev_wall)), (Duration::from_millis(2100), now_wall)));
}

/// UT for degenerate deltas
/// # Brief
/// A zero wall clock or a non-increasing CPU reading yields zero without panicking.
#[test]
fn ut_cpu_pct_degenerate_deltas_are_zero() {
    let wall = Instant::now();
    assert_eq!(0, cpu_pct(Some((Duration::from_millis(100), wall)), (Duration::from_millis(300), wall)));
    let later = wall + Duration::from_millis(100);
    assert_eq!(
        0,
        cpu_pct(Some((Duration::from_millis(300), wall)), (Duration::from_millis(300), later))
    );
}

/// UT for the first emission and the stop signal
/// # Brief
/// Start the sampler; the first sample arrives immediately with a zero percentage,
/// more follow on the interval, and none arrive after the stop signal.
#[tokio::test]
async fn ut_start_emits_immediately_then_stops() {
    let (stop, stop_receiver) = tokio::sync::watch::channel(false);
    let seen = Arc::new(Mutex::new(Vec::<SampleData>::new()));
    let sink = Arc::clone(&seen);
    let emit = Arc::new(move |data: SampleData| {
        sink.lock().unwrap().push(data);
    });
    let handle = start(Duration::from_millis(40), emit, stop_receiver.clone());
    let deadline = Instant::now() + Duration::from_secs(2);
    while seen.lock().unwrap().is_empty() && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let first = seen.lock().unwrap().first().cloned().expect("first sample arrived");
    assert_eq!(0, first.cpu_pct);
    assert!(first.rss_bytes > 0, "a real process always has a resident set");

    // 周期采样继续到达。
    let deadline = Instant::now() + Duration::from_secs(2);
    while seen.lock().unwrap().len() < 2 && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert!(seen.lock().unwrap().len() >= 2, "periodic samples follow");

    // 停止信号后不再有新样本。
    stop.send_replace(true);
    handle.await.expect("the sampler task ends");
    let frozen = seen.lock().unwrap().len();
    tokio::time::sleep(Duration::from_millis(120)).await;
    assert_eq!(frozen, seen.lock().unwrap().len());
}
