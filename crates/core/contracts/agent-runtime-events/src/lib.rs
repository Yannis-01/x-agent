//! Agent 生命周期与会话事件：状态机迁移完成后通过 Cordis `ctx.emit` 发布。
//!
//! `agent/*`、`loop/*` 是运行时内部生命周期事件；`session.*` 是客户端会话语义事件，
//! `message.part.*` 是模型回复内容块的事件；后两者的载荷直接复用 `core-wire` 的 wire DTO。
//! 订阅方通过 `ctx.on::<...>()` 按类型订阅。

use agent_runtime_contracts::execution_and_scheduling::{AgentIdentity, AgentState, RunId};
use cordis_rs::Event;
use core_wire::events::message::{EventMessagePartDelta, EventMessagePartUpdated};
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
    /// `agent/asked`：权限请求已发出，实例进入等待用户回复的 `pending`。
    AgentAskedEvent => "agent/asked"
);
lifecycle_event!(
    /// `agent/replied`：会话内待审批请求已全部回复，实例恢复运行。
    AgentRepliedEvent => "agent/replied"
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

/// `message.part.updated`：一个消息内容块被创建或它的状态发生变化，载荷是内容块的完整快照。
///
/// 模型回复的内容块在开始、完成时各发布一次；工具块在开始执行和执行结束时另外发布。
pub struct MessagePartUpdatedEvent;

impl Event for MessagePartUpdatedEvent {
    const NAME: &'static str = "agent-runtime/message-part-updated";
    type Args = EventMessagePartUpdated;
    type Output = ();
}

/// `message.part.delta`：一个消息内容块新增了一段文本，载荷是增量原文。
///
/// 文本、推理和工具输入的增量各发布一次；`field` 说明增量属于哪一种内容。
pub struct MessagePartDeltaEvent;

impl Event for MessagePartDeltaEvent {
    const NAME: &'static str = "agent-runtime/message-part-delta";
    type Args = EventMessagePartDelta;
    type Output = ();
}
