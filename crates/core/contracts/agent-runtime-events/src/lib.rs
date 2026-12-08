//后续删除start
//! 旧事件，过渡期保留，新事件见 agent-runtime-events 设计文档。
//!
//! Agent 生命周期与会话事件：状态机迁移完成后通过 Cordis `ctx.emit` 发布。
//!
//! `agent/*`、`loop/*` 是运行时内部生命周期事件；`session.*` 是客户端会话语义事件，
//! `message.part.*` 是模型回复内容块的事件；`message.created` 是模型回复开始、助手消息被认定的事件，
//! 没有完成的尝试由 `message.updated` 标记为失败；
//! 会话事件和内容块事件的载荷直接复用 `core-wire` 的 wire DTO。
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

/// 模型回复开始：说明这条助手消息属于哪个会话、用哪个标识，以及本次运行选定的模型。
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct AssistantMessageStarted {
    /// 回复所属会话的标识。
    pub session_id: String,
    /// 这次回复的消息标识；之后写入会话的内容块和每个内容块事件都用它。
    pub message_id: String,
    /// 本次运行指定的模型提供方；未指定时为空。
    pub provider_id: String,
    /// 本次运行指定的模型；未指定时取模型服务实际解析到的模型，都拿不到时为空。
    pub model_id: String,
    /// 本次运行的模式；未指定时为空，由发布对外通知的一方补成默认模式。
    pub mode: String,
}

/// 一次没有完成的尝试：它对外认定过，现在以失败结束。
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct AssistantMessageFailed {
    /// 这次尝试所属会话的标识。
    pub session_id: String,
    /// 结束的助手消息的标识，与认定它时使用的标识相同。
    pub message_id: String,
    /// 本次运行指定的模型提供方；未指定时为空。
    pub provider_id: String,
    /// 本次运行指定的模型；未指定时取模型服务实际解析到的模型，都拿不到时为空。
    pub model_id: String,
    /// 本次运行的模式；未指定时为空，由发布对外通知的一方补成默认模式。
    pub mode: String,
    /// 这条助手消息认定的时间（Unix 纪元起的毫秒数），与开始事件使用的相同。
    pub created_at_ms: u64,
    /// 这次尝试没有完成的原因，写给客户端看。
    pub error: String,
}

/// `message.updated`（助手消息以失败结束）：一次对外认定过、却没有等到成功结束的尝试结束时发布。
///
/// 尝试被重试取代、模型流出错或运行被中止都会发布；成功结束的尝试不发布。
pub struct AssistantMessageFailedEvent;

impl Event for AssistantMessageFailedEvent {
    const NAME: &'static str = "agent-runtime/assistant-message-failed";
    type Args = AssistantMessageFailed;
    type Output = ();
}

/// `message.created`（助手消息开始）：模型响应开始、这次回复的消息标识确定时发布。
///
/// 每条回复只发布一次，自动重试的每次尝试各有自己的消息标识，各发布一次；正文不随它带出。
pub struct AssistantMessageStartedEvent;

impl Event for AssistantMessageStartedEvent {
    const NAME: &'static str = "agent-runtime/assistant-message-started";
    type Args = AssistantMessageStarted;
    type Output = ();
}
//后续删除end
