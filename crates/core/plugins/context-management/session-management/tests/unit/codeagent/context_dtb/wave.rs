//! wave batching：2s 时间窗去重、新波次记账 ID、assistant 前缀去重与状态清理、按会话隔离，
//! 以及会话结束时丢弃波次状态。

use super::*;

#[test]
fn first_tool_call_opens_a_wave_with_the_timestamp_id() {
    let mut wave = WaveBatch::new();
    let counted = wave.observe(ResponseId::Tool("tool-1".to_owned()), 1_000_u64);
    assert_eq!(counted, Some("wave:1000".to_owned()));
}

#[test]
fn parallel_calls_inside_the_window_are_merged() {
    let mut wave = WaveBatch::new();
    assert_eq!(
        wave.observe(ResponseId::Tool("tool-1".to_owned()), 1_000_u64),
        Some("wave:1000".to_owned())
    );
    // 窗口内（< 2s）到达：并行调用计为同一波次。
    assert_eq!(
        wave.observe(ResponseId::Tool("tool-2".to_owned()), 1_999_u64),
        None
    );
    assert_eq!(
        wave.observe(ResponseId::Tool("tool-3".to_owned()), 2_999_u64),
        None
    );
}

#[test]
fn the_window_is_anchored_at_the_wave_start() {
    let mut wave = WaveBatch::new();
    assert_eq!(
        wave.observe(ResponseId::Tool("tool-1".to_owned()), 1_000_u64),
        Some("wave:1000".to_owned())
    );
    // 严格 2s 之外的第一条调用开启新波次（窗口不因中间调用顺延）。
    assert_eq!(
        wave.observe(ResponseId::Tool("tool-2".to_owned()), 3_000_u64),
        Some("wave:3000".to_owned())
    );
}

#[test]
fn repeated_assistant_response_is_deduped() {
    let mut wave = WaveBatch::new();
    assert_eq!(
        wave.observe(ResponseId::Assistant("resp-1".to_owned()), 1_000_u64),
        Some("assistant:resp-1".to_owned())
    );
    assert_eq!(
        wave.observe(ResponseId::Assistant("resp-1".to_owned()), 1_100_u64),
        None
    );
    assert_eq!(
        wave.observe(ResponseId::Assistant("resp-2".to_owned()), 1_200_u64),
        Some("assistant:resp-2".to_owned())
    );
}

#[test]
fn assistant_prefix_clears_the_wave_state() {
    let mut wave = WaveBatch::new();
    assert_eq!(
        wave.observe(ResponseId::Tool("tool-1".to_owned()), 1_000_u64),
        Some("wave:1000".to_owned())
    );
    // 窗口内本应被合并，但 assistant 前缀先清掉时间窗。
    assert_eq!(
        wave.observe(ResponseId::Assistant("resp-1".to_owned()), 1_500_u64),
        Some("assistant:resp-1".to_owned())
    );
    assert_eq!(
        wave.observe(ResponseId::Tool("tool-2".to_owned()), 1_600_u64),
        Some("wave:1600".to_owned())
    );
}

#[test]
fn clear_resets_the_window() {
    let mut wave = WaveBatch::new();
    assert_eq!(
        wave.observe(ResponseId::Tool("tool-1".to_owned()), 1_000_u64),
        Some("wave:1000".to_owned())
    );
    wave.clear();
    assert_eq!(
        wave.observe(ResponseId::Tool("tool-2".to_owned()), 1_100_u64),
        Some("wave:1100".to_owned())
    );
}

#[test]
fn wave_tracker_isolates_conversations() {
    let tracker = WaveTracker::new();
    assert_eq!(
        tracker.with_state("main", |wave| wave
            .observe(ResponseId::Tool("tool-1".to_owned()), 1_000_u64)),
        Some("wave:1000".to_owned())
    );
    // 另一条对话的窗口独立：同一时刻的第一条调用照常开启自己的波次。
    assert_eq!(
        tracker.with_state("agent", |wave| wave
            .observe(ResponseId::Tool("tool-9".to_owned()), 1_000_u64)),
        Some("wave:1000".to_owned())
    );
    assert_eq!(
        tracker.with_state("main", |wave| wave
            .observe(ResponseId::Tool("tool-2".to_owned()), 1_500_u64)),
        None
    );
}
