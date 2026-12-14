//! 运行时事件到 wire 结构的转换：对外事件名和载荷与迁移前一致。

use super::*;
use crate::{QueueConsumed, QueueSnapshot, QueuedInput};
use agent_runtime_contracts::execution_and_scheduling::{
    AgentIdentity, AgentState, AgentStatus, ErrorPhase, InputOrigin, LoopError, LoopErrorReason,
    LoopOutcome, LoopStatus, RunId, UsageSummary, VisibilityStatus,
};
use core_contracts::{SessionId, TurnId};
use core_wire::events::session::{
    EventSessionErrorPropertiesResult, EventSessionStateChangedPropertiesState,
};
use serde_json::json;

fn identity() -> AgentIdentity {
    AgentIdentity {
        session_id: SessionId::from("s"),
        ..Default::default()
    }
}

fn completed(outcome: LoopOutcome, abort_requested: bool) -> ev::AgentCompleted {
    ev::AgentCompleted {
        identity: identity(),
        run_id: RunId::new("run-1"),
        outcome,
        stop_reason: None,
        abort_requested,
        errors: Vec::new(),
        instance_error: None,
        agent_state: AgentState {
            status: VisibilityStatus::Idle,
            loop_status: LoopStatus::Idle,
            agent_status: AgentStatus::Idle,
        },
        usage: UsageSummary::default(),
        input_origin: InputOrigin::User,
    }
}

fn status(status: VisibilityStatus) -> ev::AgentStatusChanged {
    ev::AgentStatusChanged {
        identity: identity(),
        status,
    }
}

#[test]
fn busy_is_reported_as_running_and_idle_also_yields_session_idle() {
    let changed = session_state_changed(&status(VisibilityStatus::Busy));
    assert_eq!(changed.session_id, "s");
    assert!(matches!(
        changed.state,
        EventSessionStateChangedPropertiesState::Running
    ));
    assert!(session_idle(&status(VisibilityStatus::Busy)).is_none());

    let changed = session_state_changed(&status(VisibilityStatus::Idle));
    assert!(matches!(
        changed.state,
        EventSessionStateChangedPropertiesState::Idle
    ));
    let idle = session_idle(&status(VisibilityStatus::Idle)).unwrap();
    assert_eq!(idle.session_id, "s");
    assert!(idle.running_subagents.is_none());
}

#[test]
fn run_outcome_maps_to_the_completion_reason() {
    let reason = |payload: &ev::AgentCompleted| {
        serde_json::to_value(session_completed(payload).reason).unwrap()
    };
    assert_eq!(
        reason(&completed(LoopOutcome::Completed, false)),
        json!("completed")
    );
    assert_eq!(
        reason(&completed(LoopOutcome::Failed, false)),
        json!("failed")
    );
    assert_eq!(
        reason(&completed(LoopOutcome::Interrupted, false)),
        json!("aborted")
    );
    assert_eq!(
        reason(&completed(LoopOutcome::Completed, true)),
        json!("aborted")
    );
}

#[test]
fn errors_are_reported_as_session_error() {
    assert!(session_error(&completed(LoopOutcome::Failed, false)).is_none());

    let mut payload = completed(LoopOutcome::Failed, false);
    payload.errors.push(LoopError {
        turn_id: Some(TurnId::from("t")),
        phase: ErrorPhase::ModelRequest,
        reason: LoopErrorReason::HandlerFailed,
        message: "boom".into(),
        retryable: false,
    });
    let error = session_error(&payload).unwrap();
    assert_eq!(error.session_id.as_deref(), Some("s"));
    let text = serde_json::to_string(&error).unwrap();
    assert!(text.contains("boom"), "{text}");
    assert!(text.contains("t"), "{text}");
    // 与迁移前运行时发布的载荷一致：终态错误，不重试。
    assert_eq!(error.result, Some(EventSessionErrorPropertiesResult::Error));
    assert_eq!(error.field_final, Some(true));
    assert_eq!(error.retry, None);
}

#[test]
fn reply_start_carries_the_assistant_message_head_and_parent() {
    let info = reply_started_info(
        &ev::LlmReplyStarted {
            session_id: SessionId::from("s"),
            run_id: RunId::new("run-1"),
            turn_id: TurnId::from("t"),
            message_id: "msg-1".into(),
            provider_id: "p".into(),
            model_id: "m".into(),
            mode: String::new(),
        },
        Some("parent"),
    );
    assert_eq!(info["id"], "msg-1");
    assert_eq!(info["sessionID"], "s");
    assert_eq!(info["role"], "assistant");
    assert_eq!(info["parentID"], "parent");
    assert_eq!(info["mode"], "normal");
}

#[test]
fn only_abandoned_or_failed_replies_carry_a_failed_message_update() {
    let mut payload = ev::LlmReplyCompleted {
        session_id: SessionId::from("s"),
        run_id: RunId::new("run-1"),
        turn_id: TurnId::from("t"),
        message_id: "msg-1".into(),
        provider_id: "p".into(),
        model_id: "m".into(),
        mode: String::new(),
        created_at_ms: 10,
        outcome: ev::LlmReplyOutcome::Completed,
    };
    assert!(reply_failed_info(&payload, None).is_none());

    payload.outcome = ev::LlmReplyOutcome::Failed {
        error: "stream failed".into(),
    };
    let info = reply_failed_info(&payload, Some("parent")).unwrap();
    assert_eq!(info["id"], "msg-1");
    assert_eq!(info["finish"], "failed");
    assert_eq!(info["error"]["message"], "stream failed");
    assert_eq!(info["time"]["created"], 10);
    assert_eq!(info["mode"], "normal");
    assert_eq!(info["parentID"], "parent");

    payload.outcome = ev::LlmReplyOutcome::Abandoned {
        reason: "replaced".into(),
    };
    let info = reply_failed_info(&payload, None).unwrap();
    assert_eq!(info["error"]["message"], "replaced");
}

fn queued_input(sequence: u64, text: &str) -> QueuedInput {
    QueuedInput {
        submission_id: format!("instance-s{sequence}"),
        text: text.to_owned(),
        queued_at_ms: 1_700_000_000_000 + sequence,
    }
}

#[test]
fn queued_snapshot_projects_items_to_wire_fields() {
    let properties = queued_command_snapshot(&QueueSnapshot {
        session_id: "s".into(),
        queue: vec![queued_input(1, "first"), queued_input(2, "second")],
    });

    assert_eq!(properties.session_id, "s");
    assert_eq!(properties.queue.len(), 2);
    assert_eq!(properties.queue[0].command_uuid, "instance-s1");
    assert_eq!(properties.queue[0].text, "first");
    assert_eq!(
        properties.queue[0].input_type, "prompt",
        "the runtime has no command input type"
    );
    assert_eq!(properties.queue[0].queued_at, 1_700_000_000_001.0);
    assert_eq!(properties.queue[1].command_uuid, "instance-s2");
}

#[test]
fn queued_consumed_projects_aligned_arrays() {
    let properties = queued_command_consumed(&QueueConsumed {
        session_id: "s".into(),
        items: vec![queued_input(3, "third"), queued_input(7, "seventh")],
    });

    assert_eq!(properties.session_id, "s");
    assert_eq!(properties.command_uuids, ["instance-s3", "instance-s7"]);
    assert_eq!(properties.texts, ["third", "seventh"]);
    assert_eq!(
        properties.queued_ats,
        [1_700_000_000_003.0, 1_700_000_000_007.0]
    );
}
