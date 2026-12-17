//! 事件投影的纯函数测试：状态变化、结算顺序与载荷。

use super::*;
use agent_runtime_contracts::execution_and_scheduling::{ErrorPhase, LoopError, LoopErrorReason};
use agent_runtime_contracts::services::execution_and_scheduling::events as ev;
use cordis_plugin_sdk::Event;

fn agent_state(status: VisibilityStatus) -> AgentState {
    let mut state = state::new_state();
    state.status = status;
    state
}

fn run() -> RunId {
    RunId::new("instance-1-r1".to_owned())
}

fn names(events: &[RuntimeEvent]) -> Vec<&'static str> {
    use state::AgentEvent;
    events
        .iter()
        .map(|event| match event {
            RuntimeEvent::Lifecycle { event, .. } => match event {
                AgentEvent::Created => ev::AgentCreatedEvent::NAME,
                AgentEvent::Started => ev::AgentStartedEvent::NAME,
                AgentEvent::Asked => ev::AgentAskedEvent::NAME,
                AgentEvent::Replied => ev::AgentRepliedEvent::NAME,
                AgentEvent::Aborted => ev::AgentAbortingEvent::NAME,
                AgentEvent::Disposing => ev::AgentDisposingEvent::NAME,
                AgentEvent::Disposed => ev::AgentDisposedEvent::NAME,
                AgentEvent::LoopStarted => ev::LoopStartedEvent::NAME,
                AgentEvent::LoopAborted => ev::LoopAbortingEvent::NAME,
                AgentEvent::LoopFinished => "<no event>",
            },
            RuntimeEvent::StatusChanged(_) => ev::AgentStatusChangedEvent::NAME,
            RuntimeEvent::AgentCompleted(_) => ev::AgentCompletedEvent::NAME,
        })
        .collect()
}

fn settlement(
    outcome: LoopOutcome,
    abort_requested: bool,
    errors: Vec<LoopError>,
) -> RunSettlement {
    RunSettlement {
        identity: AgentIdentity::default(),
        run_id: run(),
        outcome,
        stop_reason: None,
        abort_requested,
        errors,
        usage: UsageSummary::default(),
        input_origin: InputOrigin::User,
        agent_error: None,
        transition: None,
        status_change: Some(StatusChange {
            before: VisibilityStatus::Busy,
            after: VisibilityStatus::Idle,
        }),
        agent_state_after: agent_state(VisibilityStatus::Idle),
    }
}

/// 结算事件带上这次 Run 的用量和输入来源，只订阅事件的客户端不必再查询一次。
#[test]
fn completed_carries_the_run_usage_and_input_origin() {
    let mut settled = settlement(LoopOutcome::Completed, false, Vec::new());
    settled.usage = UsageSummary {
        prompt_tokens: 7,
        completion_tokens: 5,
        model_requests: 2,
        ..Default::default()
    };
    settled.input_origin = InputOrigin::System {
        plugin: "goal".into(),
        kind: "continuation".into(),
    };
    let events = project_settlement(&settled);
    let payload = completed(&events);
    assert_eq!(payload.usage.prompt_tokens, 7);
    assert_eq!(payload.usage.completion_tokens, 5);
    assert_eq!(payload.usage.model_requests, 2);
    assert_eq!(payload.input_origin, settled.input_origin.clone());
}

fn completed(events: &[RuntimeEvent]) -> &ev::AgentCompleted {
    let RuntimeEvent::AgentCompleted(payload) = &events[0] else {
        panic!("first event must be agent.completed");
    };
    payload
}

#[test]
fn status_change_projects_one_event() {
    let change = StatusChange {
        before: VisibilityStatus::Busy,
        after: VisibilityStatus::Idle,
    };
    assert_eq!(
        names(&project_status_change(&change)),
        ["agent-runtime/agent.status_changed"]
    );

    let change = StatusChange {
        before: VisibilityStatus::Idle,
        after: VisibilityStatus::RequiresAction,
    };
    assert_eq!(
        names(&project_status_change(&change)),
        ["agent-runtime/agent.status_changed"]
    );

    let change = StatusChange {
        before: VisibilityStatus::Busy,
        after: VisibilityStatus::Busy,
    };
    assert!(project_status_change(&change).is_empty());
}

#[test]
fn disposed_transition_emits_only_agent_disposed() {
    let outcome = TransitionOutcome {
        event: state::AgentEvent::Disposed,
        before: VisibilityStatus::Busy,
        agent_state: agent_state(VisibilityStatus::Idle),
        run_id: None,
        agent_kind: None,
    };
    assert_eq!(
        names(&project_transition(&outcome)),
        ["agent-runtime/agent.disposed"]
    );
}

#[test]
fn finished_loop_transition_emits_no_lifecycle_event() {
    let outcome = TransitionOutcome {
        event: state::AgentEvent::LoopFinished,
        before: VisibilityStatus::Busy,
        agent_state: agent_state(VisibilityStatus::Idle),
        run_id: Some(run()),
        agent_kind: None,
    };
    assert_eq!(
        names(&project_transition(&outcome)),
        ["<no event>", "agent-runtime/agent.status_changed"]
    );
}

#[test]
fn completed_settlement_orders_completed_before_state() {
    let events = project_settlement(&settlement(LoopOutcome::Completed, false, Vec::new()));
    assert_eq!(
        names(&events),
        [
            "agent-runtime/agent.completed",
            "agent-runtime/agent.status_changed"
        ]
    );
    assert_eq!(completed(&events).outcome, LoopOutcome::Completed);
}

#[test]
fn settlement_carries_errors_in_payload() {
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
            "agent-runtime/agent.completed",
            "agent-runtime/agent.status_changed"
        ]
    );
    let completed = completed(&events);
    assert_eq!(completed.errors.len(), 1);
    assert_eq!(completed.errors[0].reason, LoopErrorReason::Transient);
}

#[test]
fn failed_settlement_reports_outcome_and_instance_error() {
    let mut settlement = settlement(LoopOutcome::Failed, false, Vec::new());
    settlement.agent_error = Some(AgentError::InstanceFaulted);
    let events = project_settlement(&settlement);
    assert_eq!(completed(&events).outcome, LoopOutcome::Failed);
    assert_eq!(
        completed(&events).instance_error,
        Some(AgentError::InstanceFaulted)
    );
}

/// 错误信息与 aborted 不是互斥关系：中止时错误原样保留在完成载荷里。
#[test]
fn aborted_with_errors_also_reports_error() {
    let error = LoopError {
        turn_id: None,
        phase: ErrorPhase::ToolExecution,
        reason: LoopErrorReason::HandlerFailed,
        message: "cancelled".to_owned(),
        retryable: false,
    };
    let events = project_settlement(&settlement(
        LoopOutcome::Interrupted,
        true,
        vec![error.clone()],
    ));
    let completed = completed(&events);
    assert!(completed.abort_requested);
    assert_eq!(completed.outcome, LoopOutcome::Interrupted);
    assert_eq!(completed.errors, vec![error]);
}

/// 错误信息与 completed 不是互斥关系：重试后成功时错误仍保留在载荷里。
#[test]
fn completed_with_errors_keeps_outcome_and_errors() {
    let error = LoopError {
        turn_id: None,
        phase: ErrorPhase::ModelRequest,
        reason: LoopErrorReason::Transient,
        message: "retried".to_owned(),
        retryable: true,
    };
    let events = project_settlement(&settlement(
        LoopOutcome::Completed,
        false,
        vec![error.clone()],
    ));
    let completed = completed(&events);
    assert_eq!(completed.outcome, LoopOutcome::Completed);
    assert_eq!(completed.errors, vec![error]);
}

/// 只有非用户中止的执行失败才进入失败诊断日志。
///
/// 用户中止按取消报告、中断按外部停止报告、自然完成与预算停止都不是失败；
/// 与 `session.error` 事件的口径一致。
#[test]
fn only_unaborted_failures_are_logged_as_run_failures() {
    assert!(is_run_failure(&completed(&project_settlement(
        &settlement(LoopOutcome::Failed, false, Vec::new())
    ))));

    for (outcome, aborted) in [
        (LoopOutcome::Failed, true),
        (LoopOutcome::Interrupted, false),
        (LoopOutcome::Interrupted, true),
        (LoopOutcome::Completed, false),
        (LoopOutcome::Stopped, false),
    ] {
        assert!(
            !is_run_failure(&completed(&project_settlement(&settlement(
                outcome.clone(),
                aborted,
                Vec::new()
            )))),
            "{outcome:?} aborted={aborted} is not a run failure"
        );
    }
}
