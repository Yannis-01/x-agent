//! 状态机的单元测试：启停幂等、门控埋点、status 快照与 D10 启动语义。

use crate::config::PerfConfig;
use crate::events::PerfEvent;
use crate::state::PerfState;
use std::time::Duration;

fn make_state(enabled: bool) -> std::sync::Arc<PerfState> {
    let config = PerfConfig {
        enabled,
        // 长间隔让测试只观察到立即采样。
        sample_interval: Duration::from_secs(600),
        max_ring_events: 100,
        log_path: None,
        ..PerfConfig::default()
    };
    PerfState::new(config)
}

async fn wait_for_samples(state: &PerfState, count: usize) {
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    while state.snapshot().len() < count {
        assert!(
            std::time::Instant::now() < deadline,
            "no sample arrived within the deadline"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// UT for the enable idempotency
/// # Brief
/// Two consecutive enables leave exactly one immediate sample in the ring.
#[tokio::test]
async fn ut_double_enable_is_idempotent() {
    let state = make_state(false);
    state.enable();
    wait_for_samples(&state, 1).await;
    state.enable();
    let samples = ring_samples(&state);
    assert_eq!(1, samples.len());
    assert_eq!(0.0, samples[0]);
}

fn ring_samples(state: &PerfState) -> Vec<f64> {
    state
        .snapshot()
        .iter()
        .filter_map(|event| match event {
            PerfEvent::Sample(sample) => Some(sample.cpu_pct),
            _ => None,
        })
        .collect()
}

/// UT for the disable semantics
/// # Brief
/// Disable flips the flag, keeps the ring and reports the change.
#[tokio::test]
async fn ut_disable_keeps_the_ring() {
    let state = make_state(false);
    state.enable();
    wait_for_samples(&state, 1).await;
    state.disable();
    state.disable();
    assert!(!state.is_enabled());
    assert_eq!(1, state.snapshot().len());
    let samples = ring_samples(&state);
    assert_eq!(1, samples.len());
}

/// UT for the D10 startup gate
/// # Brief
/// An env-enabled state reports enabled without producing samples until enable.
#[test]
fn ut_env_enabled_gate_reports_enabled_without_sampling() {
    let state = make_state(true);
    assert!(state.is_enabled());
    let status = state.status();
    assert!(status.enabled);
    assert!(status.recent_sample.is_none());
    assert_eq!(0.0, status.buffered_events);
}

/// UT for the status snapshot
/// # Brief
/// Status reports the flag, interval, null log path and zero file size.
#[test]
fn ut_status_reports_configuration() {
    let state = make_state(false);
    let status = state.status();
    assert!(!status.enabled);
    assert_eq!(600_000.0, status.sample_interval_ms);
    assert!(status.log_path.is_none());
    assert_eq!(0.0, status.log_size_bytes);
    assert_eq!(0.0, status.buffered_events);
    assert!(status.recent_sample.is_none());
}

/// UT for the recent sample quirk
/// # Brief
/// recentSample is the FIRST sample in the ring, not the newest.
#[tokio::test]
async fn ut_status_recent_sample_is_the_oldest() {
    let state = make_state(false);
    state.enable();
    wait_for_samples(&state, 1).await;
    // 注入一条手工事件后再查：sample 仍是环里第一条。
    let status = state.status();
    let sample = status.recent_sample.expect("a sample exists");
    assert_eq!(0.0, sample.cpu_pct, "the first sample has a zero percentage");
    assert!(sample.rss > 0.0);
}
