//! 只记录新提交的 Turn 终态与可核算的模型预算步数。

use agent_contracts::TurnState;
use opentelemetry::{
    KeyValue,
    metrics::{Counter, Histogram, Meter},
};
use std::sync::OnceLock;

static METRICS: OnceLock<TurnMetrics> = OnceLock::new();

struct TurnMetrics {
    terminal: Counter<u64>,
    model_steps: Histogram<u64>,
}

pub(super) fn install(meter: &Meter) {
    let _ = METRICS.set(TurnMetrics {
        terminal: meter
            .u64_counter("codeagent.turn.terminal")
            .with_unit("{turn}")
            .with_description("Newly committed terminal Turn state transitions")
            .build(),
        model_steps: meter
            .u64_histogram("codeagent.turn.model_steps")
            .with_unit("{step}")
            .with_description(
                "Model budget steps recorded by the kernel at a committed terminal outcome",
            )
            .with_boundaries(vec![1.0, 2.0, 4.0, 8.0, 16.0, 32.0, 64.0, 128.0])
            .build(),
    });
}

pub(crate) fn record_terminal(state: TurnState) {
    if let (Some(metrics), Some(outcome)) = (METRICS.get(), terminal_outcome(state)) {
        metrics
            .terminal
            .add(1, &[KeyValue::new("outcome", outcome)]);
    }
}

pub(crate) fn record_model_steps(state: TurnState, used_steps: u32) {
    if used_steps > 0
        && let (Some(metrics), Some(outcome)) = (METRICS.get(), terminal_outcome(state))
    {
        // 内核在调用前扣减预算，模型未返回回执时仍可能占用一步。
        metrics
            .model_steps
            .record(u64::from(used_steps), &[KeyValue::new("outcome", outcome)]);
    }
}

fn terminal_outcome(state: TurnState) -> Option<&'static str> {
    match state {
        TurnState::Completed => Some("completed"),
        TurnState::Failed => Some("failed"),
        TurnState::Cancelled => Some("cancelled"),
        _ => None,
    }
}
