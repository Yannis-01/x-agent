//! 新事件（`agent-runtime/` 前缀、带统一外层）的并行发布。
//!
//! 过渡期新旧事件同时发布：旧事件见 `events` 模块，订阅方仍只使用旧事件；
//! 本模块把同一批迁移和结算事实再投影成新事件，目前没有订阅方。
//!
//! 调用方必须已释放实例状态锁；`emit` 会同步分发到其他插件。

use super::events::{RunSettlement, StatusChange, TransitionOutcome};
use crate::v2::envelope::envelope;
use super::*;
use agent_runtime_contracts::services::execution_and_scheduling::events as ev;
use cordis_plugin_sdk::Event as _;

/// 需要发布的新事件；构造全部是纯函数。
#[derive(Clone, Debug)]
pub(crate) enum RuntimeEvent {
    Lifecycle {
        event: state::AgentEvent,
        agent_state: AgentState,
        run_id: Option<RunId>,
    },
    StatusChanged(VisibilityStatus),
    AgentCompleted(ev::AgentCompleted),
}

/// 发布一组新事件。调用方必须已释放状态锁。
pub(crate) fn emit(ctx: &PluginRunContext, identity: &AgentIdentity, events: &[RuntimeEvent]) {
    for event in events {
        // 事件属于通知，不参与调度决策；监听方错误不打断状态机。
        let _ = match event {
            RuntimeEvent::Lifecycle {
                event,
                agent_state,
                run_id,
            } => emit_lifecycle(
                ctx,
                identity,
                ev::AgentLifecycle {
                    identity: identity.clone(),
                    agent_state: *agent_state,
                    run_id: run_id.clone(),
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

/// 一次迁移 → 新事件：Agent 级事件 + 对外状态变化。
///
/// `Disposed` 是会话移除的终态，只发 agent 事件，不再补对外状态变化。
pub(crate) fn project_transition(outcome: &TransitionOutcome) -> Vec<RuntimeEvent> {
    let agent_event = RuntimeEvent::Lifecycle {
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

/// 对外状态变化 → `agent.status_changed`。
pub(crate) fn project_status_change(change: &StatusChange) -> Vec<RuntimeEvent> {
    if change.before == change.after {
        return Vec::new();
    }
    vec![RuntimeEvent::StatusChanged(change.after)]
}

/// 结算 → `agent.completed` → 状态迁移事件 → 对外状态变化。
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
    })];
    if let Some(transition) = &settlement.transition {
        events.extend(project_transition(transition));
    }
    if let Some(change) = &settlement.status_change {
        events.extend(project_status_change(change));
    }
    events
}
