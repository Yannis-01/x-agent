use super::*;
use crate::codeagent::compact_auto::config::{
    AutoCompactConfig, MAX_CONSECUTIVE_FAILURES, should_auto_compact, token_warning_state,
};
use crate::codeagent::compact_auto::state::AutoCompactTrackingState;
use context_management_contracts::execution_and_scheduling::agent_runtime::agentloop::QuerySource;

fn config() -> AutoCompactConfig {
    AutoCompactConfig {
        auto_enabled: true,
        disabled: false,
        pct_override: None,
        window_override: None,
        blocking_limit_override: None,
    }
}

#[test]
fn thresholds_subtract_the_documented_buffers_from_the_context_window() {
    let thresholds = config().thresholds(200_000);

    assert_eq!(thresholds.auto_compact, 187_000);
    assert_eq!(thresholds.warning, 167_000);
    assert_eq!(thresholds.error, 167_000);
    assert_eq!(thresholds.blocking_limit, 197_000);
}

#[test]
fn disabling_auto_compact_falls_back_to_the_effective_window() {
    let mut options = config();
    options.auto_enabled = false;

    let thresholds = options.thresholds(200_000);

    assert_eq!(thresholds.auto_compact, 200_000);
    assert_eq!(thresholds.warning, 180_000);
    assert_eq!(thresholds.error, 180_000);
    assert_eq!(thresholds.blocking_limit, 197_000);
}

#[test]
fn percentage_override_can_only_lower_the_threshold() {
    let mut options = config();
    options.pct_override = Some(50);
    assert_eq!(options.thresholds(200_000).auto_compact, 100_000);

    options.pct_override = Some(99);
    assert_eq!(options.thresholds(200_000).auto_compact, 187_000);
}

#[test]
fn window_and_blocking_limit_overrides_replace_their_bases() {
    let mut options = config();
    options.window_override = Some(100_000);
    options.blocking_limit_override = Some(50_000);

    let thresholds = options.thresholds(200_000);

    assert_eq!(thresholds.auto_compact, 87_000);
    assert_eq!(thresholds.blocking_limit, 50_000);
}

#[test]
fn non_positive_bases_produce_safe_zeroed_values() {
    let thresholds = config().thresholds(0);

    assert_eq!(thresholds.auto_compact, 0);
    assert!(thresholds.warning == 0 && thresholds.error == 0);

    let state = token_warning_state(10_000, 0, true, thresholds);
    assert_eq!(state.percent_left, 0);
    assert!(!state.is_above_warning_threshold);
    assert!(!state.is_above_error_threshold);
    assert!(!state.is_above_auto_compact_threshold);
    assert!(!state.is_at_blocking_limit);
}

#[test]
fn warning_state_marks_each_level_independently() {
    let thresholds = config().thresholds(200_000);

    let normal = token_warning_state(100_000, 200_000, true, thresholds);
    assert_eq!(normal.percent_left, 50);
    assert!(!normal.is_above_warning_threshold);

    let warning = token_warning_state(170_000, 200_000, true, thresholds);
    assert_eq!(warning.percent_left, 15);
    assert!(warning.is_above_warning_threshold);
    assert!(warning.is_above_error_threshold);
    assert!(!warning.is_above_auto_compact_threshold);

    let auto = token_warning_state(190_000, 200_000, true, thresholds);
    assert!(auto.is_above_auto_compact_threshold);
    assert!(!auto.is_at_blocking_limit);

    let blocking = token_warning_state(198_000, 200_000, true, thresholds);
    assert!(blocking.is_at_blocking_limit);
    assert_eq!(blocking.percent_left, 1);
}

#[test]
fn auto_compact_flag_is_required_for_the_auto_level() {
    let mut options = config();
    options.auto_enabled = false;
    let thresholds = options.thresholds(200_000);

    let state = token_warning_state(190_000, 200_000, false, thresholds);

    assert!(!state.is_above_auto_compact_threshold);
    assert!(state.is_above_warning_threshold);
}

#[test]
fn trigger_requires_enabled_auto_compaction_and_the_threshold() {
    let thresholds = config().thresholds(200_000);

    assert!(!should_auto_compact(186_999, true, thresholds));
    assert!(should_auto_compact(187_000, true, thresholds));
    assert!(!should_auto_compact(190_000, false, thresholds));
}

#[test]
fn recursion_guard_covers_compaction_owned_query_sources() {
    for source in ["compact", "session_memory", "extract_memories"] {
        assert!(recursion_guard(&QuerySource(source.to_owned())), "{source}");
    }
    assert!(!recursion_guard(&QuerySource(
        "repl_main_thread".to_owned()
    )));
}

#[test]
fn breaker_opens_after_three_non_abort_failures_and_resets_on_success() {
    let mut state = AutoCompactTrackingState::default();
    for _ in 0..MAX_CONSECUTIVE_FAILURES - 1 {
        state.record_failure();
        assert!(!state.breaker_open());
    }
    state.record_failure();
    assert!(state.breaker_open());

    state.record_success();
    assert!(!state.breaker_open());
    assert_eq!(state.consecutive_failures, 0);
    assert!(state.compacted);
}

#[test]
fn a_turn_start_cannot_begin_a_second_concurrent_compaction() {
    let mut state = AutoCompactTrackingState::default();
    state.on_turn_start("t1");

    assert!(state.begin_compaction());
    assert!(!state.begin_compaction());

    state.end_compaction();
    assert!(state.begin_compaction());
}
