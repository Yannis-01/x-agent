//! Contract tests for memory governance types, constants and service slots.

use context_management_contracts::memory::{
    CircuitBreakerState, CoveredRange, DEFAULT_GATE_CONFIG, DreamActivity, DreamScheduleConfig,
    EvictionConfig, ExperienceExtractionState, GateConfigParams, GateDecision, GateInput,
    GateReason, GateResult, MemoryTranscriptMessage, MessageRole, REFINE_INSTRUCTIONS,
    SessionMemoryTemplate, TriggerSource,
};
use cordis_rs::Service;

#[test]
fn memory_governance_service_slots_match_design_names() {
    assert_eq!(
        context_management_contracts::memory::MemoryEliminateService::NAME,
        "codeagent.memory.eliminate"
    );
    assert_eq!(
        context_management_contracts::memory::MemoryAutoWorkspaceService::NAME,
        "codeagent.memory.auto_workspace"
    );
    assert_eq!(
        context_management_contracts::memory::MemoryAutoExperienceService::NAME,
        "codeagent.memory.auto_experience"
    );
    assert_eq!(
        context_management_contracts::memory::MemoryDreamService::NAME,
        "codeagent.memory.dream"
    );
}

#[test]
fn eviction_defaults_match_design() {
    let config = EvictionConfig::default();
    assert_eq!(config.max_age_days, 15_i32);
    assert_eq!(config.min_recall_count, 3_i32);
    assert_eq!(config.protection_days, 3_i32);
    assert_eq!(config.max_files, 150_i32);
}

#[test]
fn gate_default_config_and_reasons_serialize() {
    let config = GateConfigParams::default();
    assert!(config.adaptive_gate_enabled);
    assert_eq!(config.cooldown_ms, 600_000_i64);
    assert_eq!(config.context_pressure_ratio, 0.65_f64);
    assert_eq!(config.tool_calls_between_extractions, 8_i32);
    assert_eq!(config.normal_delta_tokens, 20_000_i64);
    assert_eq!(config.high_delta_tokens, 40_000_i64);
    assert_eq!(config.memory_extract_interval, 15_i32);
    let mut computed = GateConfigParams::default();
    computed.compute_thresholds(300_000_i64);
    assert_eq!(computed.normal_delta_tokens, 20_000_i64);
    assert_eq!(computed.high_delta_tokens, 40_000_i64);
    let mut low = GateConfigParams::default();
    low.compute_thresholds(100_000_i64);
    assert_eq!(low.normal_delta_tokens, 10_000_i64);
    assert_eq!(low.high_delta_tokens, 20_000_i64);
    assert_eq!(DEFAULT_GATE_CONFIG.memory_extract_interval, 15_i32);
    assert_eq!(
        serde_json::to_string(&GateDecision::HardAttempt).unwrap(),
        "\"hard_attempt\""
    );
    assert_eq!(GateReason::CircuitBreaker.as_str(), "circuit_breaker");
    assert_eq!(
        serde_json::to_string(&GateReason::DurableSignal).unwrap(),
        "\"durable_signal\""
    );
}

#[test]
fn gate_input_result_and_transcript_types_are_usable() {
    let input = GateInput {
        eligible_delta: vec![MemoryTranscriptMessage {
            id: "u1".into(),
            role: MessageRole::User,
            text: "remember this".into(),
            timestamp_ms: 1_i64,
            subtype: None,
            tool_calls: Vec::new(),
        }],
        delta_tokens: 30_000_i64,
        context_pressure_ratio: 0.7_f64,
        has_durable_signal: true,
        has_task_boundary: false,
        tool_calls_enough: false,
        context_pressure_high: Some(true),
        cooldown_elapsed: true,
        trigger_source: TriggerSource::OrdinaryTurn,
        config: GateConfigParams::default(),
        turns_since_last_extraction: 0_u32,
        breaker_active: false,
        gate_enabled: true,
    };
    let result = GateResult {
        decision: GateDecision::Enqueue,
        reason: GateReason::HighDelta,
        signals: context_management_contracts::memory::GateSignalValues {
            delta_tokens: input.delta_tokens,
            context_pressure_ratio: input.context_pressure_ratio,
            signal_type: "high_delta".into(),
        },
    };
    assert_eq!(result.decision, GateDecision::Enqueue);
    assert_eq!(input.eligible_delta[0].role, MessageRole::User);
    assert!(CoveredRange::default().cursor_uuid.is_none());
    assert_eq!(CircuitBreakerState::default().consecutive_failures, 0_u32);
    assert_eq!(SessionMemoryTemplate::default().sections.len(), 10_usize);
    assert_eq!(
        ExperienceExtractionState::default().trailing_run_count,
        0_u32
    );
    assert_eq!(DreamScheduleConfig::default().min_hours, 24_u32);
    assert_eq!(DreamScheduleConfig::default().min_sessions, 5_u32);
    assert!(DreamActivity::default().skipped.is_empty());
}

#[test]
fn refine_instructions_contains_required_constraints() {
    assert!(REFINE_INSTRUCTIONS.contains("7 steps"));
    assert!(REFINE_INSTRUCTIONS.contains(">= 0.75 merge"));
    assert!(
        REFINE_INSTRUCTIONS.contains("Antifabrication")
            || REFINE_INSTRUCTIONS.contains("Anti-fabrication")
    );
    assert!(REFINE_INSTRUCTIONS.contains("SKILL invariant"));
    assert!(REFINE_INSTRUCTIONS.contains("without hard deletion"));
}

/// SDV for memory governance events: notification events remain enveloped.
#[test]
fn memory_governance_memory_events_keep_envelopes() {
    use context_management_contracts::memory::{
        MemoryDeleteEvent, MemoryDeletePayload, MemoryExperienceFeedbackAppliedEvent,
        MemoryExperienceFeedbackAppliedPayload, MemoryExperienceInjectCompletedEvent,
        MemoryExperienceInjectCompletedPayload, MemoryFirstRecallEvent, MemoryFirstRecallPayload,
        MemoryRecallEvent, MemoryRecallPayload, MemoryWriteEvent, MemoryWritePayload,
    };
    fn assert_envelope<E, P>()
    where
        E: cordis_rs::Event<Args = context_management_contracts::EventEnvelope<P>, Output = ()>,
    {
    }
    assert_envelope::<MemoryWriteEvent, MemoryWritePayload>();
    assert_envelope::<MemoryDeleteEvent, MemoryDeletePayload>();
    assert_envelope::<MemoryRecallEvent, MemoryRecallPayload>();
    assert_envelope::<MemoryFirstRecallEvent, MemoryFirstRecallPayload>();
    assert_envelope::<MemoryExperienceInjectCompletedEvent, MemoryExperienceInjectCompletedPayload>(
    );
    assert_envelope::<MemoryExperienceFeedbackAppliedEvent, MemoryExperienceFeedbackAppliedPayload>(
    );
}
