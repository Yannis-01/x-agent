//! Agent 生命周期事件：状态机迁移完成后通过 Cordis `ctx.emit` 发布。
//!
//! 事件名与状态机一一对应，订阅方通过 `ctx.on::<...>()` 按类型订阅。

use agent_runtime_contracts::execution_and_scheduling::{AgentIdentity, AgentState, RunId};
use cordis_rs::Event;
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
