//! 状态机事件的集中发布：状态机只产出 `AgentEvent`，本模块负责把迁移、对外状态变化和
//! 运行结算投影成 `agent-runtime/` 前缀、带统一外层的事件，并通过 `ctx.emit` 发送。
//!
//! 调用方必须已释放实例状态锁；`emit` 会同步分发到其他插件。

use super::*;
use crate::v2::envelope::envelope;
use agent_runtime_contracts::services::execution_and_scheduling::events as ev;
use cordis_plugin_sdk::Event as _;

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
    /// 派发形态；随生命周期事件发布，`None` 表示主代理。
    pub agent_kind: Option<AgentKind>,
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
    /// 这次 Run 的用量合计；Run 没有得到 Loop 报告时为零。
    pub usage: UsageSummary,
    /// 这次 Run 的输入来源。
    pub input_origin: InputOrigin,
    pub agent_error: Option<AgentError>,
    pub transition: Option<TransitionOutcome>,
    pub status_change: Option<StatusChange>,
    pub agent_state_after: AgentState,
}

/// 需要发布的事件；构造全部是纯函数，便于单测。
#[derive(Clone, Debug)]
pub(crate) enum RuntimeEvent {
    Lifecycle {
        event: state::AgentEvent,
        agent_state: AgentState,
        run_id: Option<RunId>,
        agent_kind: Option<AgentKind>,
    },
    StatusChanged(VisibilityStatus),
    AgentCompleted(ev::AgentCompleted),
}

/// 发布一组事件。调用方必须已释放状态锁。
pub(crate) fn emit(ctx: &PluginRunContext, identity: &AgentIdentity, events: &[RuntimeEvent]) {
    for event in events {
        // 事件属于通知，不参与调度决策；监听方错误不打断状态机。
        let _ = match event {
            RuntimeEvent::Lifecycle {
                event,
                agent_state,
                run_id,
                agent_kind,
            } => emit_lifecycle(
                ctx,
                identity,
                ev::AgentLifecycle {
                    identity: identity.clone(),
                    agent_state: *agent_state,
                    run_id: run_id.clone(),
                    agent_kind: *agent_kind,
                },
                *event,
            ),
            RuntimeEvent::StatusChanged(status) => {
                ctx.emit::<ev::AgentStatusChangedEvent>(envelope(
                    ev::AgentStatusChangedEvent::NAME,
                    identity.session_id.to_string(),
                    ev::AgentStatusChanged {
                        identity: identity.clone(),
                        status: *status,
                    },
                ))
            }
            RuntimeEvent::AgentCompleted(payload) => ctx.emit::<ev::AgentCompletedEvent>(envelope(
                ev::AgentCompletedEvent::NAME,
                identity.session_id.to_string(),
                payload.clone(),
            )),
        };
    }
}

fn emit_lifecycle(
    ctx: &PluginRunContext,
    identity: &AgentIdentity,
    payload: ev::AgentLifecycle,
    event: state::AgentEvent,
) -> Result<(), cordis_plugin_sdk::DispatchError> {
    use state::AgentEvent;
    let session_id = identity.session_id.to_string();
    // 生命周期事件的载荷类型相同，只是事件类型不同；统一在这里套上外层。
    macro_rules! emit_lifecycle_event {
        ($event:ty) => {
            ctx.emit::<$event>(envelope(<$event>::NAME, session_id.clone(), payload))
        };
    }
    match event {
        AgentEvent::Created => emit_lifecycle_event!(ev::AgentCreatedEvent),
        AgentEvent::Started => emit_lifecycle_event!(ev::AgentStartedEvent),
        AgentEvent::Asked => emit_lifecycle_event!(ev::AgentAskedEvent),
        AgentEvent::Replied => emit_lifecycle_event!(ev::AgentRepliedEvent),
        AgentEvent::Aborted => emit_lifecycle_event!(ev::AgentAbortingEvent),
        AgentEvent::Disposing => emit_lifecycle_event!(ev::AgentDisposingEvent),
        AgentEvent::Disposed => emit_lifecycle_event!(ev::AgentDisposedEvent),
        AgentEvent::LoopStarted => emit_lifecycle_event!(ev::LoopStartedEvent),
        AgentEvent::LoopAborted => emit_lifecycle_event!(ev::LoopAbortingEvent),
        // Loop 结束没有独立事件：这次运行的结束由 agent.completed 报告，并带上结算后的状态。
        AgentEvent::LoopFinished => Ok(()),
    }
}

/// 一次迁移 → 事件：Agent 级事件 + 对外状态变化。
///
/// `Disposed` 是会话移除的终态，只发 agent 事件，不再补对外状态变化。
pub(crate) fn project_transition(outcome: &TransitionOutcome) -> Vec<RuntimeEvent> {
    let agent_event = RuntimeEvent::Lifecycle {
        event: outcome.event,
        agent_state: outcome.agent_state,
        run_id: outcome.run_id.clone(),
        agent_kind: outcome.agent_kind,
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

/// 对外状态变化 → `agent-runtime/agent.status_changed`。
pub(crate) fn project_status_change(change: &StatusChange) -> Vec<RuntimeEvent> {
    if change.before == change.after {
        return Vec::new();
    }
    vec![RuntimeEvent::StatusChanged(change.after)]
}

/// 结算 → `agent-runtime/agent.completed` → 状态迁移事件 → 对外状态变化。
pub(crate) fn project_settlement(settlement: &RunSettlement) -> Vec<RuntimeEvent> {
    let mut events = vec![RuntimeEvent::AgentCompleted(ev::AgentCompleted {
        identity: settlement.identity.clone(),
        run_id: settlement.run_id.clone(),
        outcome: settlement.outcome.clone(),
        stop_reason: settlement.stop_reason.clone(),
        abort_requested: settlement.abort_requested,
        errors: settlement.errors.clone(),
        instance_error: settlement.agent_error,
        agent_state: settlement.agent_state_after,
        usage: settlement.usage.clone(),
        input_origin: settlement.input_origin.clone(),
    })];
    if let Some(transition) = &settlement.transition {
        events.extend(project_transition(transition));
    }
    if let Some(change) = &settlement.status_change {
        events.extend(project_status_change(change));
    }
    events
}
