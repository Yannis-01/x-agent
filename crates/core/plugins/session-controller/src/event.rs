//! 会话状态事件：把 Agent Runtime 的实例事件投影成对外的 `session.status` 通知。
//!
//! 两个来源：
//! - `agent-runtime/agent.status_changed`：正常的对外状态迁移（idle / busy / requires_action）按其结果投影。
//! - `agent-runtime/agent.created`：新实例创建完成时对外状态已经是 `busy`，而状态机没有 `idle → busy`
//!   的迁移，不会产生 `agent.status_changed`。这里补一条 `session.status(busy)`，让只订阅事件的
//!   客户端也能拿到首次运行的开场信号。
//!
//! 监听句柄在这里注册并由 `apply` 的代次持有；插件代次退役时随上下文一并撤销。

use agent_runtime_contracts::execution_and_scheduling::VisibilityStatus;
use agent_runtime_contracts::services::execution_and_scheduling::events as ev;
use cordis_plugin_sdk::{Event, Listener, PluginRunContext};
use core_wire::events::session::{
    EventSessionStatus, EventSessionStatusProperties, EventSessionStatusType, SessionStatus,
    SessionStatusBusy, SessionStatusBusyType, SessionStatusIdle, SessionStatusIdleType,
    SessionStatusRequiresAction, SessionStatusRequiresActionDetails,
    SessionStatusRequiresActionType,
};
use std::{
    io,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};

/// `session.status`：会话状态通知，由 session-controller 发布；载荷是对外的会话状态结构。
pub struct SessionStatusEvent;

impl Event for SessionStatusEvent {
    const NAME: &'static str = "session.status";
    type Args = EventSessionStatus;
    type Output = ();
}

/// 注册会话状态监听：状态迁移与实例创建各一条，事件 ID 共用一个递增序列。
pub(crate) fn mount(ctx: &PluginRunContext) -> io::Result<()> {
    let status_seq = Arc::new(AtomicU64::new(0));
    let emitter = ctx.clone();

    let _status_changed = ctx
        .on(Listener::<ev::AgentStatusChangedEvent>::sync({
            let emitter = emitter.clone();
            let status_seq = Arc::clone(&status_seq);
            move |_, payload| {
                let status = match payload.properties.status {
                    VisibilityStatus::Idle => SessionStatus::Idle(SessionStatusIdle {
                        field_type: SessionStatusIdleType::Idle,
                        running_subagents: None,
                    }),
                    VisibilityStatus::Busy => busy_status(),
                    VisibilityStatus::RequiresAction => {
                        SessionStatus::RequiresAction(SessionStatusRequiresAction {
                            field_type: SessionStatusRequiresActionType::RequiresAction,
                            details: SessionStatusRequiresActionDetails {
                                tool_name: String::new(),
                                action_description: String::new(),
                                tool_use_id: String::new(),
                                request_id: String::new(),
                                input: None,
                            },
                        })
                    }
                };
                emit_status(
                    &emitter,
                    &status_seq,
                    payload.properties.identity.session_id.to_string(),
                    status,
                );
                Ok(())
            }
        }))
        .map_err(io::Error::other)?;

    let _created = ctx
        .on(Listener::<ev::AgentCreatedEvent>::sync({
            let emitter = emitter.clone();
            let status_seq = Arc::clone(&status_seq);
            move |_, payload| {
                emit_status(
                    &emitter,
                    &status_seq,
                    payload.properties.identity.session_id.to_string(),
                    busy_status(),
                );
                Ok(())
            }
        }))
        .map_err(io::Error::other)?;
    Ok(())
}

/// 对外 `busy` 投影：新实例创建态与运行态共用。
fn busy_status() -> SessionStatus {
    SessionStatus::Busy(SessionStatusBusy {
        field_type: SessionStatusBusyType::Busy,
    })
}

/// 以会话标识递增拼出事件 ID 后发布 `session.status`。
fn emit_status(
    emitter: &PluginRunContext,
    status_seq: &AtomicU64,
    session_id: String,
    status: SessionStatus,
) {
    let id = format!(
        "evt_{}_{}",
        session_id,
        status_seq.fetch_add(1, Ordering::Relaxed)
    );
    let _ = emitter.emit::<SessionStatusEvent>(EventSessionStatus {
        id,
        field_type: EventSessionStatusType::SessionStatus,
        properties: EventSessionStatusProperties {
            session_id,
            status,
            permission_mode: None,
            stash_status: None,
        },
    });
}
