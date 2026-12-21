use codeagent_plugin_memory_management::memory_auto_workspace::{
    DURABLE_SIGNAL_PATTERNS, check_circuit_breaker, compute_gate_signals, estimate_delta_tokens,
    evaluate_gate, record_failure, record_success,
};
use context_management_contracts::memory::{
    CircuitBreakerState, GateConfigParams, GateDecision, GateInput, GateReason,
    MemoryTranscriptMessage, MessageRole, TriggerSource,
};

fn message(id: &str, role: MessageRole, text: &str) -> MemoryTranscriptMessage {
    MemoryTranscriptMessage {
        id: id.into(),
        role,
        text: text.into(),
        timestamp_ms: 1_i64,
        subtype: None,
        tool_calls: Vec::new(),
    }
}

fn input() -> GateInput {
    GateInput {
        eligible_delta: vec![message("u1", MessageRole::User, "remember this")],
        delta_tokens: 30_000_i64,
        context_pressure_ratio: 0.7_f64,
        has_durable_signal: false,
        has_task_boundary: false,
        tool_calls_enough: false,
        context_pressure_high: Some(false),
        cooldown_elapsed: true,
        trigger_source: TriggerSource::OrdinaryTurn,
        config: GateConfigParams::default(),
        turns_since_last_extraction: 0_u32,
        breaker_active: false,
        gate_enabled: true,
    }
}

fn assert_decision(
    result: context_management_contracts::memory::GateResult,
    decision: GateDecision,
    reason: GateReason,
) {
    assert_eq!(result.decision, decision);
    assert_eq!(result.reason, reason);
}

#[test]
fn gate_disabled_and_no_eligible_delta() {
    let mut value = input();
    value.gate_enabled = false;
    assert_decision(
        evaluate_gate(&value),
        GateDecision::Skip,
        GateReason::GateDisabled,
    );
    value = input();
    value.eligible_delta.clear();
    assert_decision(
        evaluate_gate(&value),
        GateDecision::Skip,
        GateReason::NoEligibleDelta,
    );
}

#[test]
fn fixed_round_mode_uses_interval() {
    let mut value = input();
    value.config.adaptive_gate_enabled = false;
    value.config.memory_extract_interval = 15_i32;
    value.turns_since_last_extraction = 14_u32;
    assert_decision(
        evaluate_gate(&value),
        GateDecision::Skip,
        GateReason::BelowFixedRound,
    );
    value.turns_since_last_extraction = 15_u32;
    assert_decision(
        evaluate_gate(&value),
        GateDecision::Enqueue,
        GateReason::FixedRound,
    );
}

#[test]
fn ordinary_disabled_cooldown_and_circuit_breaker() {
    let mut value = input();
    value.config.ordinary_turn_extraction_enabled = false;
    assert_decision(
        evaluate_gate(&value),
        GateDecision::Skip,
        GateReason::OrdinaryDisabled,
    );
    value = input();
    value.breaker_active = true;
    assert_decision(
        evaluate_gate(&value),
        GateDecision::Skip,
        GateReason::CircuitBreaker,
    );
    value = input();
    value.cooldown_elapsed = false;
    assert_decision(
        evaluate_gate(&value),
        GateDecision::Skip,
        GateReason::Cooldown,
    );
}

#[test]
fn compact_trigger_hard_attempt_after_guards() {
    let mut value = input();
    value.trigger_source = TriggerSource::Compact;
    value.delta_tokens = 1_i64;
    value.config.ordinary_turn_extraction_enabled = false;
    assert_decision(
        evaluate_gate(&value),
        GateDecision::HardAttempt,
        GateReason::CompactTrigger,
    );
}

#[test]
fn high_delta_and_signal_priority_order() {
    let mut value = input();
    value.delta_tokens = 40_000_i64;
    assert_decision(
        evaluate_gate(&value),
        GateDecision::Enqueue,
        GateReason::HighDelta,
    );

    value = input();
    value.delta_tokens = 20_000_i64;
    value.has_durable_signal = true;
    value.has_task_boundary = true;
    value.context_pressure_high = Some(true);
    value.tool_calls_enough = true;
    assert_decision(
        evaluate_gate(&value),
        GateDecision::Enqueue,
        GateReason::DurableSignal,
    );
    value.has_durable_signal = false;
    assert_decision(
        evaluate_gate(&value),
        GateDecision::Enqueue,
        GateReason::TaskBoundary,
    );
    value.has_task_boundary = false;
    assert_decision(
        evaluate_gate(&value),
        GateDecision::Enqueue,
        GateReason::ContextPressure,
    );
    value.context_pressure_high = Some(false);
    assert_decision(
        evaluate_gate(&value),
        GateDecision::Enqueue,
        GateReason::ToolCallsEnough,
    );
    value.tool_calls_enough = false;
    assert_decision(
        evaluate_gate(&value),
        GateDecision::Skip,
        GateReason::BelowThreshold,
    );
    value.delta_tokens = 19_999_i64;
    assert_decision(
        evaluate_gate(&value),
        GateDecision::Skip,
        GateReason::BelowThreshold,
    );
}

#[test]
fn invalid_config_degrades_to_internal_error() {
    let mut value = input();
    value.config.context_pressure_ratio = 2.0_f64;
    assert_decision(
        evaluate_gate(&value),
        GateDecision::Skip,
        GateReason::InternalError,
    );
}

#[test]
fn durable_signal_patterns_cover_ten_patterns_and_nine_classes() {
    assert_eq!(DURABLE_SIGNAL_PATTERNS.len(), 10_usize);
    let mut classes = std::collections::HashSet::new();
    for pattern in DURABLE_SIGNAL_PATTERNS.iter() {
        classes.insert(pattern.class);
    }
    assert_eq!(classes.len(), 9_usize);
    let messages = vec![
        message("u1", MessageRole::User, "记住以后都用 cargo test"),
        message("u2", MessageRole::Assistant, "根因就是环境变量缺失"),
        message("u3", MessageRole::User, "npm run build 是构建命令"),
    ];
    let signals = compute_gate_signals(&messages, 0.7_f64, &GateConfigParams::default());
    assert!(signals.has_durable_signal);
    assert!(signals.context_pressure_high);
    assert!(estimate_delta_tokens(&messages) > 0_i64);
    let english = vec![message(
        "u4",
        MessageRole::User,
        "Remember: always use pnpm and never use npm",
    )];
    assert!(
        compute_gate_signals(&english, 0.0_f64, &GateConfigParams::default()).has_durable_signal
    );
    let boundary = vec![message("u5", MessageRole::Assistant, "完成了，测试通过")];
    assert!(
        compute_gate_signals(&boundary, 0.0_f64, &GateConfigParams::default()).has_task_boundary
    );
}

#[test]
fn circuit_breaker_trip_cooldown_retry_and_success_reset() {
    let mut state = CircuitBreakerState::default();
    record_failure(&mut state, 1_000_i64, 600_000_i64);
    assert_eq!(state.consecutive_failures, 1_u32);
    record_failure(&mut state, 2_000_i64, 600_000_i64);
    assert_eq!(state.consecutive_failures, 2_u32);
    record_failure(&mut state, 3_000_i64, 600_000_i64);
    assert_eq!(state.consecutive_failures, 3_u32);
    assert_eq!(state.breaker_tripped_at, Some(3_000_i64));
    assert!(check_circuit_breaker(
        &mut state,
        3_000_i64 + 599_999_i64,
        600_000_i64
    ));
    assert_eq!(state.breaker_tripped_at, Some(3_000_i64));
    assert!(!check_circuit_breaker(
        &mut state,
        3_000_i64 + 600_000_i64,
        600_000_i64
    ));
    assert_eq!(state.breaker_tripped_at, None);
    assert_eq!(state.consecutive_failures, 3_u32);
    record_failure(&mut state, 700_000_i64, 600_000_i64);
    assert_eq!(state.consecutive_failures, 4_u32);
    assert_eq!(state.breaker_tripped_at, Some(700_000_i64));
    record_success(&mut state);
    assert_eq!(state.consecutive_failures, 0_u32);
    assert_eq!(state.breaker_tripped_at, None);
}
