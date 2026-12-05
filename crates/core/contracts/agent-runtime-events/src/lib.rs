//! Agent 生命周期与会话事件：状态机迁移完成后通过 Cordis `ctx.emit` 发布。
//!
//! `agent/*`、`loop/*` 是运行时内部生命周期事件；`session.*` 是客户端会话语义事件，
//! 载荷直接复用 `core-wire` 的 wire DTO。订阅方通过 `ctx.on::<...>()` 按类型订阅。

use agent_runtime_contracts::execution_and_scheduling::{AgentIdentity, AgentState, RunId};
use cordis_rs::Event;
use core_wire::events::session::{
    EventSessionCompleted, EventSessionError, EventSessionIdle, EventSessionStateChanged,
    EventSessionStatus,
};
use serde::{Deserialize, Serialize};

/// 事件负载：实例身份 + 迁移后的状态 + 本次涉及的 Run。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentLifecycleEventPayload {
    pub identity: AgentIdentity,
    pub agent_state: AgentState,
    pub run_id: Option<RunId>,
}

macro_rules! lifecycle_event {
    ($(#[$meta:meta])* $name:ident => $event:literal) => {
        $(#[$meta])*
        #[derive(Clone, Copy, Debug, Eq, PartialEq)]
        pub struct $name;

        impl Event for $name {
            const NAME: &'static str = $event;
            type Args = AgentLifecycleEventPayload;
            type Output = ();
        }
    };
}

lifecycle_event!(
    /// `agent/created`：实例创建完成。
    AgentCreatedEvent => "agent/created"
);
lifecycle_event!(
    /// `agent/started`：一次 Run 开始执行。
    AgentStartedEvent => "agent/started"
);
lifecycle_event!(
    /// `agent/aborted`：Abort 已受理。
    AgentAbortedEvent => "agent/aborted"
);
lifecycle_event!(
    /// `agent/disposing`：实例进入关闭流程。
    AgentDisposingEvent => "agent/disposing"
);
lifecycle_event!(
    /// `agent/disposed`：worker 退出，实例终态。
    AgentDisposedEvent => "agent/disposed"
);
lifecycle_event!(
    /// `loop/started`：Loop 开始执行。
    LoopStartedEvent => "loop/started"
);
lifecycle_event!(
    /// `loop/aborted`：Loop 收到取消。
    LoopAbortedEvent => "loop/aborted"
);
lifecycle_event!(
    /// `loop/finished`：Loop 返回并完成结算。
    LoopFinishedEvent => "loop/finished"
);

macro_rules! session_event {
    ($(#[$meta:meta])* $name:ident => $event:literal, $args:ty) => {
        $(#[$meta])*
        #[derive(Clone, Copy, Debug, Eq, PartialEq)]
        pub struct $name;

        impl Event for $name {
            const NAME: &'static str = $event;
            type Args = $args;
            type Output = ();
        }
    };
}

session_event!(
    /// `session.state_changed`：对外会话状态（idle/busy/requires_action）变化。
    SessionStateChangedEvent => "session.state_changed", EventSessionStateChanged
);
session_event!(
    /// `session.idle`：会话回到空闲。
    SessionIdleEvent => "session.idle", EventSessionIdle
);
session_event!(
    /// `session.completed`：一次 Run 结束（completed/failed/aborted）。
    SessionCompletedEvent => "session.completed", EventSessionCompleted
);
session_event!(
    /// `session.error`：一次 Run 以错误结束。
    SessionErrorEvent => "session.error", EventSessionError
);
session_event!(
    /// `session.status`：会话状态通知（由 session-controller 监听 state_changed 后转发）。
    SessionStatusEvent => "session.status", EventSessionStatus
);
