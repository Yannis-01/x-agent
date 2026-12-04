use super::*;
use crate::runtime_unit_support::limits;
use serde_json::json;

#[test]
fn sequence_capacity_keeps_failure_and_one_terminal_even_when_progress_exhausts() {
    let collector = ProgressCollector::new(&limits(1));
    collector.state.lock().unwrap().next_sequence = Some(u64::MAX - 2);
    let now = Instant::now();
    let (last, _) = collector
        .accept("first".into(), json!(1), now)
        .unwrap()
        .unwrap();
    assert_eq!(last, u64::MAX - 2);
    assert!(collector.accept("second".into(), json!(2), now).is_err());
    assert!(
        !collector
            .state
            .lock()
            .unwrap()
            .channels
            .contains_key("second")
    );
    assert_eq!(collector.control_sequence(), u64::MAX - 1);
    assert!(collector.seal().is_empty());
    assert_eq!(collector.result_sequence(), u64::MAX);
    assert!(collector.accept("late".into(), json!(3), now).is_err());
}

#[test]
fn counter_overflow_and_invalid_delta_leave_the_entire_channel_unchanged() {
    let collector = ProgressCollector::new(&limits(1));
    let now = Instant::now();
    collector
        .accept("counter".into(), json!({"good":1}), now)
        .unwrap();
    collector
        .state
        .lock()
        .unwrap()
        .channels
        .get_mut("counter")
        .unwrap()
        .reports = u64::MAX;
    assert!(
        collector
            .accept("counter".into(), json!({"bad":2}), now)
            .is_err()
    );
    let state = collector.state.lock().unwrap();
    let channel = &state.channels["counter"];
    assert_eq!(channel.reports, u64::MAX);
    assert_eq!(channel.tail.len(), 1);
    assert_eq!(channel.tail[0].0, json!({"good":1}));
}

#[test]
fn independent_time_and_final_seal_keep_complete_values_and_clear_all_state() {
    let mut config = limits(1);
    config.max_progress_tail_entries = std::num::NonZeroUsize::new(2).unwrap();
    let collector = ProgressCollector::new(&config);
    let now = Instant::now();
    assert!(
        collector
            .accept("a".into(), json!({"one":1}), now)
            .unwrap()
            .is_some()
    );
    assert!(
        collector
            .accept("a".into(), json!({"two":2}), now)
            .unwrap()
            .is_none()
    );
    assert!(
        collector
            .accept("b".into(), json!([3]), now)
            .unwrap()
            .is_some()
    );
    let (_, a) = collector
        .accept(
            "a".into(),
            json!({"three":3}),
            now + config.progress_interval,
        )
        .unwrap()
        .unwrap();
    assert_eq!(a.reports, 3);
    assert_eq!(a.coalesced, 1);
    assert_eq!(a.tail, vec![json!({"two":2}), json!({"three":3})]);
    assert_eq!(a.tail_omitted, 1);
    assert!(
        collector
            .accept("b".into(), json!([4]), now)
            .unwrap()
            .is_none()
    );
    let pending = collector.seal();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].1.channel, "b");
    assert_eq!(pending[0].1.delta, json!([4]));
    assert!(collector.state.lock().unwrap().channels.is_empty());
    assert!(collector.seal().is_empty());
}

#[test]
fn byte_tail_eviction_keeps_complete_unicode_json_values() {
    let mut config = limits(1);
    config.max_progress_delta_bytes = std::num::NonZeroUsize::new(7).unwrap();
    config.max_progress_tail_bytes = std::num::NonZeroUsize::new(7).unwrap();
    let collector = ProgressCollector::new(&config);
    let now = Instant::now();
    collector
        .accept("unicode".into(), json!("文"), now)
        .unwrap();
    collector
        .accept("unicode".into(), json!("字"), now)
        .unwrap();
    let pending = collector.seal();
    assert_eq!(pending[0].1.tail, vec![json!("字")]);
    assert_eq!(pending[0].1.serialized_bytes, 10);
    assert_eq!(pending[0].1.tail_omitted, 1);
}
