//! 事件投影的纯函数测试：状态变化、结算顺序与错误负载。

use super::*;
use agent_runtime_contracts::execution_and_scheduling::{ErrorPhase, LoopError, LoopErrorReason};
use core_wire::events::session::{
    EventSessionCompletedPropertiesReason, EventSessionCompletedPropertiesReasonVariant1,
    EventSessionCompletedPropertiesReasonVariant2, EventSessionCompletedPropertiesReasonVariant3,
};

fn agent_state(status: VisibilityStatus) -> AgentState {
    let mut state = state::new_state();
    state.status = status;
    state
}

fn identity() -> AgentIdentity {
    AgentIdentity {
        runtime_id: "runtime-1".into(),
        session_id: "session-1".into(),
        agent_instance_id: "instance-1".into(),
    }
}

fn run() -> RunId {
    RunId::new("instance-1-r1".to_owned())
}

fn names(events: &[RuntimeEvent]) -> Vec<&'static str> {
    events
        .iter()
        .map(|event| match event {
            RuntimeEvent::Agent { event, .. } => event.name(),
            RuntimeEvent::SessionStateChanged(_) => "session.state_changed",
            RuntimeEvent::SessionIdle => "session.idle",
            RuntimeEvent::SessionCompleted { .. } => "session.completed",
            RuntimeEvent::SessionError(_) => "session.error",
        })
        .collect()
}

fn settlement(
    outcome: LoopOutcome,
    abort_requested: bool,
    errors: Vec<LoopError>,
) -> RunSettlement {
    RunSettlement {
        run_id: run(),
        outcome,
        abort_requested,
        errors,
        agent_error: None,
        transition: None,
        status_change: Some(StatusChange {
            before: VisibilityStatus::Busy,
            after: VisibilityStatus::Idle,
        }),
    }
}

#[test]
fn status_change_projects_state_and_idle() {
    let change = StatusChange {
        before: VisibilityStatus::Busy,
        after: VisibilityStatus::Idle,
    };
    assert_eq!(
        names(&project_status_change(&change)),
        ["session.state_changed", "session.idle"]
    );

    let change = StatusChange {
        before: VisibilityStatus::Idle,
        after: VisibilityStatus::RequiresAction,
    };
    assert_eq!(
        names(&project_status_change(&change)),
        ["session.state_changed"]
    );

    let change = StatusChange {
        before: VisibilityStatus::Busy,
        after: VisibilityStatus::Busy,
    };
    assert!(project_status_change(&change).is_empty());
}

#[test]
fn disposed_transition_suppresses_session_events() {
    let outcome = TransitionOutcome {
        event: state::AgentEvent::Disposed,
        before: VisibilityStatus::Busy,
        agent_state: agent_state(VisibilityStatus::Idle),
        run_id: None,
    };
    assert_eq!(names(&project_transition(&outcome)), ["agent/disposed"]);
}

#[test]
fn completed_settlement_orders_completed_before_state() {
    let events = project_settlement(&settlement(LoopOutcome::Completed, false, Vec::new()));
    assert_eq!(
        names(&events),
        ["session.completed", "session.state_changed", "session.idle"]
    );
    let RuntimeEvent::SessionCompleted { reason, .. } = &events[0] else {
        panic!("first event must be completed");
    };
    assert_eq!(
        reason,
        &EventSessionCompletedPropertiesReason::Variant1(
            EventSessionCompletedPropertiesReasonVariant1::Completed
        )
    );
}

#[test]
fn stopped_with_errors_emits_completed_then_error() {
    let error = LoopError {
        turn_id: None,
        phase: ErrorPhase::ModelRequest,
        reason: LoopErrorReason::Transient,
        message: "boom".to_owned(),
        retryable: true,
    };
    let events = project_settlement(&settlement(LoopOutcome::Stopped, false, vec![error]));
    assert_eq!(
        names(&events),
        [
            "session.completed",
            "session.state_changed",
            "session.idle",
            "session.error"
        ]
    );
    let RuntimeEvent::SessionCompleted { reason, .. } = &events[0] else {
        panic!("first event must be completed");
    };
    assert_eq!(
        reason,
        &EventSessionCompletedPropertiesReason::Variant1(
            EventSessionCompletedPropertiesReasonVariant1::Completed
        )
    );
    let RuntimeEvent::SessionError(EventSessionErrorPropertiesError::UnknownError(error)) =
        &events[3]
    else {
        panic!("last event must be UnknownError");
    };
    assert_eq!(error.error_code.as_deref(), Some("ModelRequest:Transient"));
    assert_eq!(error.data.message, "boom");
}

#[test]
fn failed_settlement_uses_failed_reason_and_agent_error() {
    let mut settlement = settlement(LoopOutcome::Failed, false, Vec::new());
    settlement.agent_error = Some(AgentError::InstanceFaulted);
    let events = project_settlement(&settlement);
    assert_eq!(
        names(&events),
        [
            "session.completed",
            "session.state_changed",
            "session.idle",
            "session.error"
        ]
    );
    let RuntimeEvent::SessionCompleted { reason, .. } = &events[0] else {
        panic!("first event must be completed");
    };
    assert_eq!(
        reason,
        &EventSessionCompletedPropertiesReason::Variant2(
            EventSessionCompletedPropertiesReasonVariant2::Failed
        )
    );
}

/// 错误信息与 completed/aborted 不是互斥关系：只要有错误信息就补发 error。
#[test]
fn aborted_with_errors_also_reports_error() {
    let error = LoopError {
        turn_id: None,
        phase: ErrorPhase::ToolExecution,
        reason: LoopErrorReason::HandlerFailed,
        message: "cancelled".to_owned(),
        retryable: false,
    };
    let events = project_settlement(&settlement(LoopOutcome::Interrupted, true, vec![error]));
    assert_eq!(
        names(&events),
        [
            "session.completed",
            "session.state_changed",
            "session.idle",
            "session.error"
        ]
    );
    let RuntimeEvent::SessionCompleted { reason, .. } = &events[0] else {
        panic!("first event must be completed");
    };
    assert_eq!(
        reason,
        &EventSessionCompletedPropertiesReason::Variant3(
            EventSessionCompletedPropertiesReasonVariant3::Aborted
        )
    );
}

/// 错误信息与 completed 不是互斥关系：重试后成功也要补发 error。
#[test]
fn completed_with_errors_still_emits_error() {
    let error = LoopError {
        turn_id: None,
        phase: ErrorPhase::ModelRequest,
        reason: LoopErrorReason::Transient,
        message: "retried".to_owned(),
        retryable: true,
    };
    let events = project_settlement(&settlement(LoopOutcome::Completed, false, vec![error]));
    assert_eq!(
        names(&events),
        [
            "session.completed",
            "session.state_changed",
            "session.idle",
            "session.error"
        ]
    );
}
