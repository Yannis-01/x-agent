//! 只根据 State 成功提交的状态迁移发布会话状态。
use crate::plugin::event_envelope;
use agent_runtime_contracts::execution_and_scheduling::VisibilityStatus;
use agent_runtime_contracts::services::execution_and_scheduling::events::AgentStatusChangedEvent;
use cordis_plugin_sdk::{Event, Listener, PluginRunContext};
use core_domain_events::{EventEnvelope, EventVisibility};
use core_wire::events::session::{
    EventSessionStatusProperties, SessionStatus, SessionStatusBusy, SessionStatusBusyType,
    SessionStatusIdle, SessionStatusIdleType, SessionStatusRequiresAction,
    SessionStatusRequiresActionDetails, SessionStatusRequiresActionType,
};
use session_state_contracts::{SessionStatus as StateStatus, SessionStatusChangedEvent};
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

/// 将旧内核的实例状态转换为会话状态。
pub(crate) fn kernel_status(status: VisibilityStatus) -> StateStatus {
    match status {
        VisibilityStatus::Idle => StateStatus::Idle,
        VisibilityStatus::Busy => StateStatus::Busy,
        VisibilityStatus::RequiresAction => StateStatus::RequiresAction,
    }
}

/// 监听状态迁移；实例创建本身不产生会话状态事件。
pub(crate) fn mount(ctx: &PluginRunContext, v2: bool) -> io::Result<()> {
    let emitter = ctx.clone();
    if v2 {
        ctx.on(Listener::<SessionStatusChangedEvent>::sync(
            move |_, payload| {
                emit_status(
                    &emitter,
                    payload.session_id.to_string(),
                    public_status(payload.current),
                );
                Ok(())
            },
        ))
        .map_err(io::Error::other)?;
    } else {
        ctx.on(Listener::<AgentStatusChangedEvent>::sync(
            move |_, payload| {
                let status = kernel_status(payload.properties.status);
                emit_status(
                    &emitter,
                    payload.properties.identity.session_id.to_string(),
                    public_status(status),
                );
                Ok(())
            },
        ))
        .map_err(io::Error::other)?;
    }
    Ok(())
}

/// 将内部迁移映射到已有的会话状态协议。
fn public_status(status: StateStatus) -> SessionStatus {
    match status {
        StateStatus::Idle => SessionStatus::Idle(SessionStatusIdle {
            field_type: SessionStatusIdleType::Idle,
            running_subagents: None,
        }),
        StateStatus::Busy => busy_status(),
        StateStatus::RequiresAction => SessionStatus::RequiresAction(SessionStatusRequiresAction {
            field_type: SessionStatusRequiresActionType::RequiresAction,
            details: SessionStatusRequiresActionDetails {
                tool_name: String::new(),
                action_description: String::new(),
                tool_use_id: String::new(),
                request_id: String::new(),
                input: None,
            },
        }),
    }
}

/// 对外 `busy` 投影：只用于已提交的状态迁移。
fn busy_status() -> SessionStatus {
    SessionStatus::Busy(SessionStatusBusy {
        field_type: SessionStatusBusyType::Busy,
    })
}

/// 发布 `session.status`：事实装进统一信封，路由由外层会话归属推导。
fn emit_status(emitter: &PluginRunContext, session_id: String, status: SessionStatus) {
    let _ = emitter.emit::<SessionStatusEvent>(status_envelope(session_id, status));
}
