//! Convert contract values to fixed categories. Never format a payload or its errors.
use crate::trace::{Details, FailureInfo, Outcome, Summary, Usage};
use agent_runtime_contracts::{
    execution_and_scheduling::{
        ErrorPhase, InputOrigin, LoopErrorReason, LoopOutcome, StopReason, ToolFailureKind,
        ToolResult,
    },
    services::execution_and_scheduling::events::AgentCompleted,
};

pub(super) fn error(reason: LoopErrorReason) -> &'static str {
    match reason {
        LoopErrorReason::HandlerFailed => "handler_failed",
        LoopErrorReason::ContextLimitExceeded => "context_limit_exceeded",
        LoopErrorReason::Transient => "transient",
        LoopErrorReason::InvalidRequest => "invalid_request",
        LoopErrorReason::Cancelled => "cancelled",
        LoopErrorReason::BeforeHook => "before_hook",
        LoopErrorReason::AfterHook => "after_hook",
        LoopErrorReason::Event => "event",
        LoopErrorReason::FinalizeIncomplete => "finalize_incomplete",
        LoopErrorReason::ContinuationFailed => "continuation_failed",
        LoopErrorReason::CleanupFailed => "cleanup_failed",
        LoopErrorReason::HandleAlreadyStarted => "handle_already_started",
    }
}

fn phase(value: ErrorPhase) -> &'static str {
    match value {
        ErrorPhase::LoopStart => "loop_start",
        ErrorPhase::TurnStart => "turn_start",
        ErrorPhase::ContextAssembly => "context_assembly",
        ErrorPhase::ModelRequest => "model_request",
        ErrorPhase::ToolExecution => "tool_execution",
        ErrorPhase::Finalize => "finalize",
        ErrorPhase::TurnEnd => "turn_end",
        ErrorPhase::Continuation => "continuation",
        ErrorPhase::Cleanup => "cleanup",
        ErrorPhase::LoopEnd => "loop_end",
    }
}

fn stop(reason: &StopReason) -> &'static str {
    match reason {
        StopReason::MaxTurns => "max_turns",
        StopReason::MaxTokens => "max_tokens",
        StopReason::MaxToolCalls => "max_tool_calls",
        StopReason::MaxContinuations => "max_continuations",
        StopReason::UnknownUsage => "unknown_usage",
        StopReason::ContextLimitReached => "context_limit_reached",
        StopReason::RecoveryExhausted => "recovery_exhausted",
        StopReason::StopHookBlocked => "stop_hook_blocked",
        StopReason::Requested(_) => "requested",
        _ => "other",
    }
}

pub(super) fn summary(p: &AgentCompleted) -> (Outcome, Summary) {
    let (outcome, loop_outcome) = match p.outcome {
        LoopOutcome::Completed => (Outcome::Completed, "completed"),
        LoopOutcome::Failed => (Outcome::Failed, "failed"),
        LoopOutcome::Stopped => (Outcome::Stopped, "stopped"),
        LoopOutcome::Interrupted => (Outcome::Cancelled, "interrupted"),
    };
    // A late abort changes the externally reported status even when the loop completed.
    let reported = if p.abort_requested {
        Outcome::Cancelled
    } else {
        outcome
    };
    let summary = Summary {
        usage: Usage {
            prompt: p.usage.prompt_tokens,
            completion: p.usage.completion_tokens,
            models: p.usage.model_requests,
            tools: p.usage.tool_calls,
        },
        origin: match p.input_origin {
            InputOrigin::User => "user",
            InputOrigin::System { .. } => "system",
        },
        loop_outcome,
        abort_requested: p.abort_requested,
        instance_faulted: p.instance_error.is_some(),
        stop_reason: p.stop_reason.as_ref().map(stop),
        error_count: p.errors.len() as u64,
        first_error: p.errors.first().map(|e| FailureInfo {
            phase: phase(e.phase),
            reason: error(e.reason),
            retryable: e.retryable,
        }),
    };
    (reported, summary)
}

pub(super) fn tool(result: &ToolResult) -> (Outcome, Details) {
    let (outcome, failure, truncated) = match result {
        ToolResult::Completed(data) => {
            let outcome = if data.is_error {
                Outcome::Failed
            } else {
                Outcome::Completed
            };
            (outcome, None, Some(data.truncated))
        }
        ToolResult::Failed { kind, .. } => {
            let label = match kind {
                ToolFailureKind::Rejected => "rejected",
                ToolFailureKind::Timeout => "timeout",
                ToolFailureKind::Execution => "execution",
                ToolFailureKind::Unavailable => "unavailable",
                _ => "other",
            };
            (Outcome::Failed, Some(label), None)
        }
        ToolResult::Rejected { .. } => (Outcome::Rejected, None, None),
        ToolResult::Cancelled => (Outcome::Cancelled, None, None),
        ToolResult::Skipped => (Outcome::Skipped, None, None),
        ToolResult::OutcomeUnknown => (Outcome::Unknown, None, None),
    };
    (outcome, Details::Tool { failure, truncated })
}
