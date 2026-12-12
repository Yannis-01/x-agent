use super::*;
use crate::trace::Summary;
use agent_runtime_contracts::execution_and_scheduling::{
    AgentError, AgentState, AgentStatus, ErrorPhase, InputOrigin, LoopError, LoopErrorReason,
    LoopOutcome, LoopStatus, StopReason, ToolFailureKind, ToolResult, ToolResultData, UsageSummary,
    VisibilityStatus,
};

fn notification(stage: LoopStage, turn: Option<&str>) -> ev::EventEnvelope<LoopStageNotification> {
    ev::EventEnvelope::new(
        "event-1",
        "agent-runtime/loop.stage",
        "2026-12-12T02:00:00.000Z",
        LoopStageNotification {
            session_id: "s".into(),
            run_id: "r".into(),
            turn_id: turn.map(Into::into),
            stage,
        },
    )
}

#[test]
fn internal_keys_accept_printable_provider_ids_without_relaxing_export_rules() {
    let stats = Diagnostics::default();
    for raw in ["call+7", "call|7", "message=42", "request@a"] {
        assert_eq!(key(raw).ok().as_deref(), Some(raw));
        assert!(optional_name(raw, &stats).is_none());
    }
    assert!(optional_name("", &stats).is_none());
    assert_eq!(stats.filtered_fields.get(), 4);
    assert!(key(&"x".repeat(256)).is_ok());
    for raw in ["", "a b", "a\rb", "a\nb", "非 ASCII", &"x".repeat(257)] {
        assert!(matches!(key(raw), Err(Skip::Filtered)));
    }
    for raw in ["/local/path", "a/../b", "https://example.org", "C:/private"] {
        assert!(matches!(id(raw), Err(Skip::Filtered)));
    }
}

#[test]
fn unrelated_stages_are_ignored_but_missing_model_turns_count_as_filtered() {
    let (tx, mut rx) = mpsc::channel(4);
    let stats = Diagnostics::default();
    for kind in [
        LoopStage::TurnStart,
        LoopStage::Before(Phase::ToolExecution),
    ] {
        enqueue(&tx, &stats, stage(notification(kind, None), &stats));
    }
    assert_eq!(stats.filtered_fields.get(), 0);
    let missing = notification(LoopStage::Before(Phase::ModelRequest), None);
    enqueue(&tx, &stats, stage(missing, &stats));
    assert_eq!(stats.filtered_fields.get(), 1);
    assert_eq!(stats.input_overflow.get(), 0);
    assert!(rx.try_recv().is_err());
}

#[test]
fn model_stage_can_fail_before_the_first_reply_and_loop_end_carries_turns() {
    let stats = Diagnostics::default();
    let before = notification(LoopStage::Before(Phase::ModelRequest), Some("r/1"));
    assert!(matches!(
        stage(before, &stats),
        Ok(Fact::Begin(_, Operation::ModelPhase(t), Kind::ModelPhase)) if t == "r/1"
    ));
    let after = notification(
        LoopStage::After {
            phase: Phase::ModelRequest,
            result: PhaseResult::Failed,
            skipped: None,
            error: Some(LoopErrorReason::InvalidRequest),
            tool_call_count: None,
        },
        Some("r/1"),
    );
    assert!(matches!(
        stage(after, &stats),
        Ok(Fact::Finish(
            _, Operation::ModelPhase(t), Outcome::Failed,
            Details::ModelPhase { error: Some("invalid_request") }
        )) if t == "r/1"
    ));
    let end = notification(
        LoopStage::LoopEnd {
            outcome: LoopOutcome::Failed,
            stop_reason: None,
            turn_count: 1,
        },
        None,
    );
    assert!(matches!(stage(end, &stats), Ok(Fact::Turns(_, 1))));
}

#[test]
fn pressure_reserves_the_last_sixteenth_for_run_boundaries() {
    let (tx, mut rx) = mpsc::channel(32);
    let stats = Diagnostics::default();
    for _ in 0..30 {
        enqueue(&tx, &stats, Ok(Fact::Created("s".into())));
    }
    assert_eq!(tx.capacity(), 2);
    assert_eq!(stats.input_overflow.get(), 0);
    enqueue(&tx, &stats, Ok(Fact::Created("discard".into())));
    assert_eq!(tx.capacity(), 2);
    assert_eq!(stats.input_overflow.get(), 1);
    let start = || stage(notification(LoopStage::LoopStart, None), &stats);
    enqueue(&tx, &stats, start());
    let end = run("s", "r").map(|run| Fact::End(run, Outcome::Completed, Summary::default()));
    enqueue(&tx, &stats, end);
    assert_eq!(tx.capacity(), 0);
    enqueue(&tx, &stats, start());
    assert_eq!(stats.input_overflow.get(), 2);
    for _ in 0..30 {
        assert!(matches!(rx.try_recv().unwrap().fact, Fact::Created(_)));
    }
    assert!(matches!(rx.try_recv().unwrap().fact, Fact::Start { .. }));
    assert!(matches!(rx.try_recv().unwrap().fact, Fact::End(..)));
}

#[test]
fn run_summary_preserves_abort_and_final_outcome_without_free_form_text() {
    let error = LoopError {
        turn_id: None,
        phase: ErrorPhase::ModelRequest,
        reason: LoopErrorReason::Transient,
        message: "private error".into(),
        retryable: true,
    };
    let mut completed = ev::AgentCompleted {
        identity: Default::default(),
        run_id: "r".into(),
        outcome: LoopOutcome::Completed,
        stop_reason: Some(StopReason::Requested("private reason".into())),
        abort_requested: true,
        errors: vec![
            error.clone(),
            LoopError {
                phase: ErrorPhase::Cleanup,
                ..error
            },
        ],
        instance_error: Some(AgentError::InstanceFaulted),
        agent_state: AgentState {
            status: VisibilityStatus::Idle,
            agent_status: AgentStatus::Idle,
            loop_status: LoopStatus::Idle,
        },
        usage: UsageSummary {
            prompt_tokens: 9,
            completion_tokens: 4,
            model_requests: 2,
            tool_calls: 3,
        },
        input_origin: InputOrigin::System {
            plugin: "private plugin".into(),
            kind: "private kind".into(),
        },
    };
    let (reported, summary) = labels::summary(&completed);
    assert!(matches!(reported, Outcome::Cancelled));
    assert_eq!(summary.loop_outcome, "completed");
    assert!(summary.abort_requested && summary.instance_faulted);
    assert_eq!(summary.origin, "system");
    assert_eq!(summary.stop_reason, Some("requested"));
    assert_eq!(summary.error_count, 2);
    let first = summary.first_error.unwrap();
    assert_eq!(first.phase, "model_request");
    assert_eq!(first.reason, "transient");
    assert!(first.retryable);
    assert_eq!((summary.usage.prompt, summary.usage.completion), (9, 4));
    assert_eq!((summary.usage.models, summary.usage.tools), (2, 3));
    completed.stop_reason = Some(StopReason::UnknownUsage);
    completed.input_origin = InputOrigin::User;
    completed.outcome = LoopOutcome::Interrupted;
    let (_, summary) = labels::summary(&completed);
    assert_eq!(summary.origin, "user");
    assert_eq!(summary.loop_outcome, "interrupted");
    assert_eq!(summary.stop_reason, Some("unknown_usage"));
}

#[test]
fn tool_failures_and_truncated_business_errors_are_distinct() {
    let failure = ToolResult::Failed {
        kind: ToolFailureKind::Timeout,
        detail: "private error".into(),
    };
    assert!(matches!(
        labels::tool(&failure),
        (
            Outcome::Failed,
            Details::Tool {
                failure: Some("timeout"),
                truncated: None
            }
        )
    ));
    let result = ToolResult::Completed(ToolResultData {
        content: "private result".into(),
        structured: None,
        truncated: true,
        is_error: true,
    });
    assert!(matches!(
        labels::tool(&result),
        (
            Outcome::Failed,
            Details::Tool {
                failure: None,
                truncated: Some(true)
            }
        )
    ));
}
