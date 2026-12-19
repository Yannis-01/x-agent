use super::*;
use crate::codeagent::compact_auto::config::{
    AutoCompactConfig, MAX_CONSECUTIVE_FAILURES, UserAutoCompactSettings, should_auto_compact,
    token_warning_state,
};
use crate::codeagent::compact_auto::state::AutoCompactTrackingState;
use context_management_contracts::QuerySource;
use core_contracts::SessionId;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use super::InFlightCompaction;
use agent_runtime_contracts::execution_and_scheduling::RunId;

/// 一个带在途压缩标记的会话状态表。
fn compacting_sessions(
    session_id: &SessionId,
) -> Arc<Mutex<HashMap<SessionId, AutoCompactTrackingState>>> {
    let sessions: Arc<Mutex<HashMap<SessionId, AutoCompactTrackingState>>> = Arc::default();
    assert!(
        sessions
            .lock()
            .unwrap()
            .entry(session_id.clone())
            .or_default()
            .begin_compaction(RunId::new("r"))
            .is_some(),
    );
    sessions
}

#[test]
fn dropping_the_in_flight_guard_releases_the_compacting_flag() {
    let session_id = SessionId::from("11111111-2222-3333-4444-555555555555");
    let sessions = compacting_sessions(&session_id);

    // 压缩流程在登记结果之前被丢弃：守卫析构时复位在途标记。
    drop(InFlightCompaction::new(
        Arc::clone(&sessions),
        session_id.clone(),
    ));

    let mut sessions = sessions.lock().unwrap();
    assert!(!sessions[&session_id].compacting);
    assert!(
        sessions
            .get_mut(&session_id)
            .is_some_and(|state| state.begin_compaction(RunId::new("r")).is_some()),
        "复位后可以再次触发"
    );
}

#[test]
fn releasing_the_guard_does_not_revive_a_closed_session() {
    let session_id = SessionId::from("11111111-2222-3333-4444-555555555555");
    let sessions = compacting_sessions(&session_id);
    let guard = InFlightCompaction::new(Arc::clone(&sessions), session_id.clone());
    // 会话关闭先清理了状态。
    sessions.lock().unwrap().remove(&session_id);

    drop(guard);

    assert!(sessions.lock().unwrap().get(&session_id).is_none());
}

fn config() -> AutoCompactConfig {
    AutoCompactConfig {
        auto_enabled: true,
        disabled: false,
        auto_compact_thrd: None,
        pct_override: None,
        window_override: None,
        blocking_limit_override: None,
    }
}

#[test]
fn thresholds_default_to_ninety_percent_of_the_context_window() {
    let thresholds = config().thresholds(200_000);

    assert_eq!(thresholds.auto_compact, 180_000);
    assert_eq!(thresholds.warning, 160_000);
    assert_eq!(thresholds.error, 160_000);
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
    assert_eq!(options.thresholds(200_000).auto_compact, 180_000);
}

#[test]
fn percentage_override_is_clamped_to_the_documented_floor() {
    let mut options = config();
    options.pct_override = Some(10);

    // 比例下限 50%：覆写得再低也只降到窗口的一半。
    assert_eq!(options.thresholds(200_000).auto_compact, 100_000);
}

#[test]
fn configured_threshold_ratio_takes_priority_and_is_clamped() {
    let mut options = config();
    options.auto_compact_thrd = Some(0.65);
    assert_eq!(options.thresholds(200_000).auto_compact, 130_000);

    // 超出 [0.5, 0.95] 的比例夹到边界。
    options.auto_compact_thrd = Some(0.3);
    assert_eq!(options.thresholds(200_000).auto_compact, 100_000);
    options.auto_compact_thrd = Some(1.0);
    assert_eq!(options.thresholds(200_000).auto_compact, 190_000);
}

#[test]
fn user_settings_are_read_from_the_global_settings_document() {
    let configured = UserAutoCompactSettings::from_value(&serde_json::json!({
        "autoCompactEnabled": false,
        "autoCompactThrd": 0.65,
    }));
    assert_eq!(configured.enabled, Some(false));
    assert_eq!(configured.threshold_ratio, Some(0.65));

    let missing = UserAutoCompactSettings::from_value(&serde_json::json!({ "theme": "dark" }));
    assert_eq!(
        missing,
        UserAutoCompactSettings {
            enabled: None,
            threshold_ratio: None,
        }
    );

    // 无效的比例（非数字、不在 (0, 1] 内）按未配置处理，落到构建期比例。
    for invalid in [
        serde_json::json!("0.65"),
        serde_json::json!(0_i64),
        serde_json::json!(1.5_f64),
        serde_json::json!(null),
    ] {
        let view = serde_json::json!({ "autoCompactThrd": invalid });
        assert_eq!(
            UserAutoCompactSettings::from_value(&view).threshold_ratio,
            None,
            "{invalid}"
        );
    }
}

#[test]
fn user_settings_take_priority_over_the_process_level_config() {
    let mut options = config();
    options.auto_compact_thrd = Some(0.8);

    let overlaid = options.clone().with_user(UserAutoCompactSettings {
        enabled: Some(true),
        threshold_ratio: Some(0.65),
    });
    assert!(overlaid.auto_enabled);
    assert_eq!(overlaid.thresholds(200_000).auto_compact, 130_000);

    // 用户关闭自动压缩：不再按比例推导，阈值基准切为有效窗口。
    let disabled = options.with_user(UserAutoCompactSettings {
        enabled: Some(false),
        threshold_ratio: None,
    });
    assert!(!disabled.auto_enabled);
    assert_eq!(disabled.thresholds(200_000).auto_compact, 200_000);
}

#[test]
fn window_and_blocking_limit_overrides_replace_their_bases() {
    let mut options = config();
    options.window_override = Some(100_000);
    options.blocking_limit_override = Some(50_000);

    let thresholds = options.thresholds(200_000);

    assert_eq!(thresholds.auto_compact, 90_000);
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

    let warning = token_warning_state(165_000, 200_000, true, thresholds);
    assert_eq!(warning.percent_left, 17);
    assert!(warning.is_above_warning_threshold);
    assert!(warning.is_above_error_threshold);
    assert!(!warning.is_above_auto_compact_threshold);

    let auto = token_warning_state(185_000, 200_000, true, thresholds);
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

    assert!(!should_auto_compact(179_999, true, thresholds));
    assert!(should_auto_compact(180_000, true, thresholds));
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

    assert!(state.begin_compaction(RunId::new("r1")).is_some());
    assert!(
        state.begin_compaction(RunId::new("r1")).is_none(),
        "已有在途压缩时同一轮不能再触发"
    );

    state.end_compaction();
    assert!(state.begin_compaction(RunId::new("r1")).is_some());
}

#[test]
fn aborting_a_run_cancels_its_in_flight_compaction() {
    let mut state = AutoCompactTrackingState::default();
    let cancellation = state
        .begin_compaction(RunId::new("r1"))
        .expect("the first compaction begins");

    assert!(state.abort_run(Some(RunId::new("r1"))));

    assert!(cancellation.is_cancelled());
}

#[test]
fn aborting_another_run_keeps_the_in_flight_compaction() {
    let mut state = AutoCompactTrackingState::default();
    let cancellation = state
        .begin_compaction(RunId::new("r1"))
        .expect("the first compaction begins");

    assert!(!state.abort_run(Some(RunId::new("r2"))));

    assert!(!cancellation.is_cancelled());
}

#[test]
fn an_abort_without_a_run_cancels_any_in_flight_compaction() {
    let mut state = AutoCompactTrackingState::default();
    let cancellation = state
        .begin_compaction(RunId::new("r1"))
        .expect("the first compaction begins");

    assert!(state.abort_run(None));

    assert!(cancellation.is_cancelled());
}

#[test]
fn a_compaction_begun_after_the_abort_starts_cancelled() {
    let mut state = AutoCompactTrackingState::default();
    state.abort_run(Some(RunId::new("r1")));

    // 中止先于压缩登记到达：同一 Run 内更晚开始的压缩拿到已取消的令牌。
    let late = state
        .begin_compaction(RunId::new("r1"))
        .expect("the aborted run still enters the compaction request");
    assert!(late.is_cancelled());

    // 中止记录按 Run 归属，新 Run 的压缩照常进行。
    state.end_compaction();
    let next_run = state
        .begin_compaction(RunId::new("r2"))
        .expect("a new run begins its compaction");
    assert!(!next_run.is_cancelled());
}

#[test]
fn ending_a_compaction_releases_its_token() {
    let mut state = AutoCompactTrackingState::default();
    state
        .begin_compaction(RunId::new("r1"))
        .expect("the first compaction begins");

    state.end_compaction();

    // 压缩已结束：之后的中止没有可取消的对象，也不能把令牌留给下一次压缩。
    assert!(!state.abort_run(Some(RunId::new("r1"))));
    let next = state
        .begin_compaction(RunId::new("r2"))
        .expect("a new run begins its compaction");
    assert!(!next.is_cancelled());
}

/// 会话不存在不是压缩失败：不计入熔断，否则拼错或已删除的 ID 会被永久熔断。
#[test]
fn a_missing_session_does_not_open_the_circuit_breaker() {
    let operation_id = "op-1".to_owned();
    let outcome = Err(CompactionFailure::Failed {
        kind: SESSION_NOT_FOUND_KIND,
        error: "SessionNotFound".to_owned(),
        operation_id,
    });

    let (reason, error, record) = classify_outcome(outcome);

    assert_eq!(reason, CompactionEndReason::Auto);
    assert_eq!(
        error.as_deref(),
        Some("SessionNotFound"),
        "诊断正文原样带给调用方"
    );
    assert_eq!(record, None, "会话不存在不计入熔断计数");
}

/// 其它失败按原样计一次失败（保持既有熔断语义）。
#[test]
fn other_failures_still_count_towards_the_breaker() {
    let operation_id = "op-2".to_owned();
    let outcome = Err(CompactionFailure::Failed {
        kind: "engine",
        error: "Engine(\"engine\")".to_owned(),
        operation_id,
    });

    let (_, _, record) = classify_outcome(outcome);

    assert_eq!(record, Some(false));
}
