//! Six-step gate decision, durable signal regexes and circuit breaker.

use std::{collections::HashSet, sync::LazyLock};

use context_management_contracts::memory::{
    CircuitBreakerState, GateConfigParams, GateDecision, GateInput, GateReason, GateResult,
    GateSignalValues, GateSignalsResult, MemoryTranscriptMessage, MessageRole,
};
use regex::Regex;

/// Durable signal semantic class (9 classes across 10 patterns).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DurableSignalClass {
    ExplicitRememberZh,
    ExplicitRememberEn,
    StablePreferenceZh,
    StablePreferenceEn,
    Prohibition,
    ProjectRule,
    CommandFact,
    EnvironmentFact,
    DebugConclusion,
}

/// One precompiled durable signal pattern.
#[derive(Debug)]
pub struct DurableSignalPattern {
    pub id: &'static str,
    pub class: DurableSignalClass,
    pub regex: Regex,
}

const RAW_PATTERNS: &[(&str, DurableSignalClass, &str)] = &[
    (
        "explicit_remember_zh",
        DurableSignalClass::ExplicitRememberZh,
        r"(记住|记一下|别忘了|不要忘记|记下来)",
    ),
    (
        "explicit_remember_en",
        DurableSignalClass::ExplicitRememberEn,
        r"(?i)\b(remember|keep in mind|don'?t forget|do not forget)\b",
    ),
    (
        "stable_preference_zh",
        DurableSignalClass::StablePreferenceZh,
        r"(以后都?|每次都|始终|一直|默认|偏好).{0,30}(用|走|选|不要|别)",
    ),
    (
        "stable_preference_zh_alt",
        DurableSignalClass::StablePreferenceZh,
        r"(以后都?|每次都|始终|一直).{0,20}(这样|这么)",
    ),
    (
        "stable_preference_en",
        DurableSignalClass::StablePreferenceEn,
        r"(?i)\b(prefer|always use|default to|from now on)\b",
    ),
    (
        "prohibition",
        DurableSignalClass::Prohibition,
        r"(?i)(不要|禁止|切勿|别用|绝对不能|\bnever\b|must not|do not|don'?t)",
    ),
    (
        "project_rule",
        DurableSignalClass::ProjectRule,
        r"(?i)(AGENTS\.md|\.cac/rules|项目规范|项目约定|代码规范|repository rule|project convention)",
    ),
    (
        "command_fact",
        DurableSignalClass::CommandFact,
        r"(?i)(构建命令|启动命令|测试命令|运行命令|npm run|pnpm |cargo |pytest|make |mvn |gradle )",
    ),
    (
        "environment_fact",
        DurableSignalClass::EnvironmentFact,
        r"(?i)(环境变量|端口|配置路径|依赖版本|node 版本|rust 版本|python 版本|\bENV\b|\bPORT\b|\bPATH\b)",
    ),
    (
        "debug_conclusion",
        DurableSignalClass::DebugConclusion,
        r"(?i)(根因|原因在于|排查结论|问题出在|修复方案|root cause|the issue is|fixed by|solution:)",
    ),
];

/// Precompiled durable signal patterns (10 patterns, 9 semantic classes).
pub static DURABLE_SIGNAL_PATTERNS: LazyLock<Vec<DurableSignalPattern>> = LazyLock::new(|| {
    RAW_PATTERNS
        .iter()
        .filter_map(|(id, class, pattern)| {
            Regex::new(pattern).ok().map(|regex| DurableSignalPattern {
                id,
                class: *class,
                regex,
            })
        })
        .collect()
});

const TASK_BOUNDARY_PATTERNS: &[&str] = &[
    "完成了",
    "完成",
    "搞定",
    "实现了",
    "测试通过",
    "构建通过",
    "已修复",
    "done",
    "finished",
    "completed",
    "all tests pass",
    "fixed",
];

/// Estimate delta tokens from message text (`chars / 4`).
pub fn estimate_delta_tokens(messages: &[MemoryTranscriptMessage]) -> i64 {
    let chars: usize = messages
        .iter()
        .map(|message| message.text.chars().count())
        .sum();
    let tokens = chars / 4_usize;
    i64::try_from(tokens.max(1_usize)).unwrap_or(i64::MAX)
}

/// Whether any durable signal pattern matches the messages.
pub fn has_durable_signal(messages: &[MemoryTranscriptMessage]) -> bool {
    let mut classes = HashSet::new();
    for message in messages {
        for pattern in DURABLE_SIGNAL_PATTERNS.iter() {
            if pattern.regex.is_match(&message.text) {
                classes.insert(pattern.class);
            }
        }
    }
    !classes.is_empty()
}

fn has_task_boundary(messages: &[MemoryTranscriptMessage]) -> bool {
    messages.iter().any(|message| {
        let lower = message.text.to_ascii_lowercase();
        TASK_BOUNDARY_PATTERNS
            .iter()
            .any(|pattern| lower.contains(pattern))
    })
}

/// Compute all gate signals from messages and context pressure.
pub fn compute_gate_signals(
    messages: &[MemoryTranscriptMessage],
    context_pressure_ratio: f64,
    config: &GateConfigParams,
) -> GateSignalsResult {
    let tool_calls: usize = messages
        .iter()
        .map(|message| message.tool_calls.len())
        .sum();
    let tool_threshold =
        usize::try_from(config.tool_calls_between_extractions.max(1_i32)).unwrap_or(usize::MAX);
    GateSignalsResult {
        context_pressure_high: context_pressure_ratio >= config.context_pressure_ratio,
        has_durable_signal: has_durable_signal(messages),
        has_task_boundary: has_task_boundary(messages),
        tool_calls_enough: tool_calls >= tool_threshold,
    }
}

fn gate_result(decision: GateDecision, reason: GateReason, input: &GateInput) -> GateResult {
    GateResult {
        decision,
        reason,
        signals: GateSignalValues {
            delta_tokens: input.delta_tokens,
            context_pressure_ratio: input.context_pressure_ratio,
            signal_type: reason.as_str().to_owned(),
        },
    }
}

fn medium_signal_reason(input: &GateInput) -> Option<GateReason> {
    if input.has_durable_signal {
        return Some(GateReason::DurableSignal);
    }
    if input.has_task_boundary {
        return Some(GateReason::TaskBoundary);
    }
    let pressure = input
        .context_pressure_high
        .unwrap_or(input.context_pressure_ratio >= input.config.context_pressure_ratio);
    if pressure {
        return Some(GateReason::ContextPressure);
    }
    if input.tool_calls_enough {
        return Some(GateReason::ToolCallsEnough);
    }
    None
}

/// Six-step gate decision with fixed priority ordering.
pub fn evaluate_gate(input: &GateInput) -> GateResult {
    if !input.gate_enabled {
        return gate_result(GateDecision::Skip, GateReason::GateDisabled, input);
    }
    if input.eligible_delta.is_empty() {
        return gate_result(GateDecision::Skip, GateReason::NoEligibleDelta, input);
    }
    if !input.config.is_valid() {
        return gate_result(GateDecision::Skip, GateReason::InternalError, input);
    }
    if !input.config.adaptive_gate_enabled {
        let interval = input.config.memory_extract_interval.max(1_i32);
        let turns = i32::try_from(input.turns_since_last_extraction).unwrap_or(i32::MAX);
        return if turns >= interval {
            gate_result(GateDecision::Enqueue, GateReason::FixedRound, input)
        } else {
            gate_result(GateDecision::Skip, GateReason::BelowFixedRound, input)
        };
    }
    if input.trigger_source == context_management_contracts::memory::TriggerSource::OrdinaryTurn
        && !input.config.ordinary_turn_extraction_enabled
    {
        return gate_result(GateDecision::Skip, GateReason::OrdinaryDisabled, input);
    }
    if input.breaker_active {
        return gate_result(GateDecision::Skip, GateReason::CircuitBreaker, input);
    }
    if !input.cooldown_elapsed {
        return gate_result(GateDecision::Skip, GateReason::Cooldown, input);
    }
    if input.trigger_source == context_management_contracts::memory::TriggerSource::Compact {
        return gate_result(GateDecision::HardAttempt, GateReason::CompactTrigger, input);
    }
    if input.delta_tokens >= input.config.high_delta_tokens {
        return gate_result(GateDecision::Enqueue, GateReason::HighDelta, input);
    }
    if input.delta_tokens >= input.config.normal_delta_tokens
        && let Some(reason) = medium_signal_reason(input)
    {
        return gate_result(GateDecision::Enqueue, reason, input);
    }
    gate_result(GateDecision::Skip, GateReason::BelowThreshold, input)
}

/// Record one non-abort extraction failure (3 consecutive failures trip the breaker).
pub fn record_failure(state: &mut CircuitBreakerState, now_ms: i64, cooldown_ms: i64) {
    state.consecutive_failures = state.consecutive_failures.saturating_add(1_u32);
    if state.consecutive_failures >= 3_u32 {
        state.breaker_tripped_at = Some(now_ms);
    }
    let _ = cooldown_ms;
}

/// Reset the breaker after a successful extraction.
pub fn record_success(state: &mut CircuitBreakerState) {
    state.consecutive_failures = 0_u32;
    state.breaker_tripped_at = None;
}

/// Check whether the breaker is active; clears an expired breaker to allow one retry.
pub fn check_circuit_breaker(
    state: &mut CircuitBreakerState,
    now_ms: i64,
    cooldown_ms: i64,
) -> bool {
    match state.breaker_tripped_at {
        Some(tripped_at) if now_ms.saturating_sub(tripped_at) < cooldown_ms => true,
        Some(_) => {
            state.breaker_tripped_at = None;
            false
        }
        None => false,
    }
}

/// Whether an error represents an aborted extraction (excluded from failure counts).
pub fn is_abort_error(error: &context_management_contracts::memory::MemoryError) -> bool {
    error
        .message()
        .map(|message| {
            let lower = message.to_ascii_lowercase();
            lower.contains("abort") || lower.contains("cancel")
        })
        .unwrap_or(false)
}

/// Convert a role to a stable diagnostic label.
pub fn role_label(role: MessageRole) -> &'static str {
    match role {
        MessageRole::User => "user",
        MessageRole::Assistant => "assistant",
        MessageRole::System => "system",
        MessageRole::Tool => "tool",
        MessageRole::Attachment => "attachment",
        MessageRole::Extension => "extension",
        MessageRole::CompactBoundary => "compact_boundary",
        MessageRole::RevertBoundary => "revert_boundary",
    }
}
