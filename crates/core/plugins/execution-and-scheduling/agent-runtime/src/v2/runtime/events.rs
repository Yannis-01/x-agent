//后续删除start
//! 状态机事件的集中发布：状态机只产出 `AgentEvent`，本模块负责把迁移/结算事实
//! 投影成 `agent/*`、`loop/*` 与 `session.*` 事件，并统一通过 `ctx.emit` 发送。
//!
//! 调用方必须已释放实例状态锁；`emit` 会同步分发到其他插件。

use super::*;
use core_wire::events::session::{
    EventSessionCompleted, EventSessionCompletedProperties, EventSessionCompletedPropertiesReason,
    EventSessionCompletedPropertiesReasonVariant1, EventSessionCompletedPropertiesReasonVariant2,
    EventSessionCompletedPropertiesReasonVariant3, EventSessionCompletedType, EventSessionError,
    EventSessionErrorProperties, EventSessionErrorPropertiesError,
    EventSessionErrorPropertiesResult, EventSessionErrorType, EventSessionIdle,
    EventSessionIdleProperties, EventSessionIdleType, EventSessionStateChanged,
    EventSessionStateChangedProperties, EventSessionStateChangedPropertiesState,
    EventSessionStateChangedType, UnknownError, UnknownErrorData, UnknownErrorName,
};
use std::sync::atomic::{AtomicU64, Ordering};

#[cfg(test)]
#[path = "../../../tests/unit/v2/runtime/events.rs"]
mod tests;

/// 状态机一次迁移：Agent 级/Loop 级事件 + 前后对外状态。
#[derive(Clone, Debug)]
pub(crate) struct TransitionOutcome {
    pub event: state::AgentEvent,
    pub before: VisibilityStatus,
    pub agent_state: AgentState,
    pub run_id: Option<RunId>,
}

/// 只发生对外状态变化（没有 Agent 级迁移）的变更，如受理输入时 idle → busy。
#[derive(Clone, Copy, Debug)]
pub(crate) struct StatusChange {
    pub before: VisibilityStatus,
    pub after: VisibilityStatus,
}

/// 一次 Run 的结算事实；由 worker 在锁内采集、锁外发布。
#[derive(Clone, Debug)]
pub(crate) struct RunSettlement {
    pub identity: AgentIdentity,
    pub run_id: RunId,
    pub outcome: LoopOutcome,
    pub stop_reason: Option<StopReason>,
    pub abort_requested: bool,
    pub errors: Vec<LoopError>,
    pub agent_error: Option<AgentError>,
    pub transition: Option<TransitionOutcome>,
    pub status_change: Option<StatusChange>,
    pub agent_state_after: AgentState,
}

/// 需要发布的事件；构造全部是纯函数，便于单测。
#[derive(Clone, Debug)]
pub(crate) enum RuntimeEvent {
    Agent {
        event: state::AgentEvent,
        agent_state: AgentState,
        run_id: Option<RunId>,
    },
    SessionStateChanged(EventSessionStateChangedPropertiesState),
    SessionIdle,
    SessionCompleted {
        run_id: RunId,
        reason: EventSessionCompletedPropertiesReason,
    },
    SessionError(EventSessionErrorPropertiesError),
}

/// 发布一组事件。调用方必须已释放状态锁。
pub(crate) fn emit(
    ctx: &PluginRunContext,
    ids: &AtomicU64,
    identity: &AgentIdentity,
    events: &[RuntimeEvent],
) {
    let session = identity.session_id.to_string();
    for event in events {
        let id = format!("evt_{}_{}", session, ids.fetch_add(1, Ordering::Relaxed));
        let result = match event {
            RuntimeEvent::Agent {
                event,
                agent_state,
                run_id,
            } => emit_agent(ctx, identity, *event, *agent_state, run_id.clone()),
            RuntimeEvent::SessionStateChanged(state) => {
                ctx.emit::<SessionStateChangedEvent>(EventSessionStateChanged {
                    id,
                    field_type: EventSessionStateChangedType::SessionStateChanged,
                    properties: EventSessionStateChangedProperties {
                        session_id: session.clone(),
                        state: state.clone(),
                    },
                })
            }
            RuntimeEvent::SessionIdle => ctx.emit::<SessionIdleEvent>(EventSessionIdle {
                id,
                field_type: EventSessionIdleType::SessionIdle,
                properties: EventSessionIdleProperties {
                    session_id: session.clone(),
                    running_subagents: None,
                },
            }),
            RuntimeEvent::SessionCompleted { run_id, reason } => {
                ctx.emit::<SessionCompletedEvent>(EventSessionCompleted {
                    id,
                    field_type: EventSessionCompletedType::SessionCompleted,
                    properties: EventSessionCompletedProperties {
                        session_id: session.clone(),
                        prompt_id: run_id.to_string(),
                        reason: reason.clone(),
                        error: None,
                    },
                })
            }
            RuntimeEvent::SessionError(error) => ctx.emit::<SessionErrorEvent>(EventSessionError {
                id,
                field_type: EventSessionErrorType::SessionError,
                properties: EventSessionErrorProperties {
                    session_id: Some(session.clone()),
                    error: Some(error.clone()),
                    result: Some(EventSessionErrorPropertiesResult::Error),
                    retry: None,
                    attempt: None,
                    max_retries: None,
                    field_final: Some(true),
                    retry_delay_ms: None,
                },
            }),
        };
        // 通知事件不参与调度决策；监听方错误不应打断状态机。
        let _ = result;
    }
}

fn emit_agent(
    ctx: &PluginRunContext,
    identity: &AgentIdentity,
    event: state::AgentEvent,
    agent_state: AgentState,
    run_id: Option<RunId>,
) -> Result<(), cordis_plugin_sdk::DispatchError> {
    let payload = AgentLifecycleEventPayload {
        identity: identity.clone(),
        agent_state,
        run_id,
    };
    match event {
        state::AgentEvent::Created => ctx.emit::<AgentCreatedEvent>(payload),
        state::AgentEvent::Started => ctx.emit::<AgentStartedEvent>(payload),
        state::AgentEvent::Asked => ctx.emit::<AgentAskedEvent>(payload),
        state::AgentEvent::Replied => ctx.emit::<AgentRepliedEvent>(payload),
        state::AgentEvent::Aborted => ctx.emit::<AgentAbortedEvent>(payload),
        state::AgentEvent::Disposing => ctx.emit::<AgentDisposingEvent>(payload),
        state::AgentEvent::Disposed => ctx.emit::<AgentDisposedEvent>(payload),
        state::AgentEvent::LoopStarted => ctx.emit::<LoopStartedEvent>(payload),
        state::AgentEvent::LoopAborted => ctx.emit::<LoopAbortedEvent>(payload),
        state::AgentEvent::LoopFinished => ctx.emit::<LoopFinishedEvent>(payload),
    }
}

/// 一次迁移 → 事件：Agent 级事件 + 对外状态变化。
///
/// `Disposed` 是会话移除的终态，只发 agent 事件，不再补 `session.state_changed/idle`。
pub(crate) fn project_transition(outcome: &TransitionOutcome) -> Vec<RuntimeEvent> {
    let agent_event = RuntimeEvent::Agent {
        event: outcome.event,
        agent_state: outcome.agent_state,
        run_id: outcome.run_id.clone(),
    };
    if outcome.event == state::AgentEvent::Disposed {
        return vec![agent_event];
    }
    let mut events = vec![agent_event];
    events.extend(project_status_change(&StatusChange {
        before: outcome.before,
        after: outcome.agent_state.status,
    }));
    events
}

/// 对外状态变化 → `session.state_changed`，变为 idle 时追加 `session.idle`。
pub(crate) fn project_status_change(change: &StatusChange) -> Vec<RuntimeEvent> {
    if change.before == change.after {
        return Vec::new();
    }
    let mut events = vec![RuntimeEvent::SessionStateChanged(wire_state(change.after))];
    if change.after == VisibilityStatus::Idle {
        events.push(RuntimeEvent::SessionIdle);
    }
    events
}

/// 结算 → 终态事件（completed/aborted/failed）→ 迁移事件 → 状态事件 → `session.error`。
///
/// `session.error` 与其它事件**并列**：只要本次结算有错误信息（`errors` 非空或实例
/// 故障）就补发，且固定最后发出。
pub(crate) fn project_settlement(settlement: &RunSettlement) -> Vec<RuntimeEvent> {
    let mut events = Vec::new();
    let aborted = settlement.abort_requested || settlement.outcome == LoopOutcome::Interrupted;
    let reason = if aborted {
        EventSessionCompletedPropertiesReason::Variant3(
            EventSessionCompletedPropertiesReasonVariant3::Aborted,
        )
    } else if settlement.outcome == LoopOutcome::Failed {
        EventSessionCompletedPropertiesReason::Variant2(
            EventSessionCompletedPropertiesReasonVariant2::Failed,
        )
    } else {
        EventSessionCompletedPropertiesReason::Variant1(
            EventSessionCompletedPropertiesReasonVariant1::Completed,
        )
    };
    events.push(RuntimeEvent::SessionCompleted {
        run_id: settlement.run_id.clone(),
        reason,
    });
    if let Some(transition) = &settlement.transition {
        events.extend(project_transition(transition));
    }
    if let Some(change) = &settlement.status_change {
        events.extend(project_status_change(change));
    }
    // 错误事件最后发；错误信息非空即发，与 completed/aborted 并列。
    if let Some(error) = build_error(settlement) {
        events.push(RuntimeEvent::SessionError(error));
    }
    events
}

fn wire_state(status: VisibilityStatus) -> EventSessionStateChangedPropertiesState {
    match status {
        VisibilityStatus::Idle => EventSessionStateChangedPropertiesState::Idle,
        VisibilityStatus::Busy => EventSessionStateChangedPropertiesState::Running,
        VisibilityStatus::RequiresAction => EventSessionStateChangedPropertiesState::RequiresAction,
    }
}

fn build_error(settlement: &RunSettlement) -> Option<EventSessionErrorPropertiesError> {
    let (error_code, message, reference) = if let Some(error) = settlement.errors.last() {
        (
            format!("{:?}:{:?}", error.phase, error.reason),
            error.message.clone(),
            error.turn_id.as_ref().map(ToString::to_string),
        )
    } else if let Some(error) = &settlement.agent_error {
        (format!("{error:?}"), error.to_string(), None)
    } else {
        // 没有错误信息时不发 session.error。
        return None;
    };
    Some(EventSessionErrorPropertiesError::UnknownError(
        UnknownError {
            name: UnknownErrorName::UnknownError,
            error_code: Some(error_code),
            data: UnknownErrorData {
                message,
                field_ref: reference,
            },
        },
    ))
}
//后续删除end
