//! 会话状态事件：把 Agent Runtime 的实例事件投影成对外的 `session.status` 通知。
//!
//! 两个来源：
//! - `agent-runtime/agent.status_changed`：正常的对外状态迁移（idle / busy / requires_action）按其结果投影。
//! - `agent-runtime/agent.created`：新实例创建完成时对外状态已经是 `busy`，而状态机没有 `idle → busy`
//!   的迁移，不会产生 `agent.status_changed`。这里补一条 `session.status(busy)`，让只订阅事件的
//!   客户端也能拿到首次运行的开场信号。
//!
//! 监听句柄在这里注册并由 `apply` 的代次持有；插件代次退役时随上下文一并撤销。

use crate::plugin::event_envelope;
use agent_runtime_contracts::execution_and_scheduling::VisibilityStatus;
use agent_runtime_contracts::services::execution_and_scheduling::events as ev;
use cordis_plugin_sdk::{Event, Listener, PluginRunContext};
use core_domain_events::{EventEnvelope, EventVisibility};
use core_wire::events::session::{
    EventSessionStatusProperties, SessionStatus, SessionStatusBusy, SessionStatusBusyType,
    SessionStatusIdle, SessionStatusIdleType, SessionStatusRequiresAction,
    SessionStatusRequiresActionDetails, SessionStatusRequiresActionType,
};
use std::io;

/// `session.status`：会话状态通知，由 session-controller 发布；载荷是对外的会话状态结构。
pub struct SessionStatusEvent;

impl Event for SessionStatusEvent {
    const NAME: &'static str = "session.status";
    type Args = EventEnvelope<EventSessionStatusProperties>;
    type Output = ();
}

/// 事件来源：登记进信封的发布方标识。
const EVENT_SOURCE: &str = "session-controller";

/// 把会话状态事实装进统一信封：编号与时间由本插件生成，路由交给外层 `session_id`。
pub(crate) fn status_envelope(
    session_id: String,
    status: SessionStatus,
) -> EventEnvelope<EventSessionStatusProperties> {
    EventEnvelope::new(
        event_envelope::now_event_id(),
        SessionStatusEvent::NAME,
        event_envelope::now_rfc3339(),
        EventSessionStatusProperties {
            session_id: session_id.clone(),
            status,
            permission_mode: None,
            stash_status: None,
        },
    )
    .with_visibility(EventVisibility::Public)
    .with_source(EVENT_SOURCE)
    .with_session_id(session_id)
}

/// 注册会话状态监听：状态迁移与实例创建各一条，信封编号由本进程序列生成。
pub(crate) fn mount(ctx: &PluginRunContext) -> io::Result<()> {
    let emitter = ctx.clone();

    let _status_changed = ctx
        .on(Listener::<ev::AgentStatusChangedEvent>::sync({
            let emitter = emitter.clone();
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
            move |_, payload| {
                emit_status(
                    &emitter,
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

/// 发布 `session.status`：事实装进统一信封，路由由外层会话归属推导。
fn emit_status(emitter: &PluginRunContext, session_id: String, status: SessionStatus) {
    let _ = emitter.emit::<SessionStatusEvent>(status_envelope(session_id, status));
}
