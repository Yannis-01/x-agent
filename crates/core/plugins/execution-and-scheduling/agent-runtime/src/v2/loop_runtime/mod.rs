//! 为每次 Run 创建单独句柄，处理业务执行、取消受理和报告结算。

mod context;
mod context_assembly_invoke;
mod decision;
mod engine;
mod extensions;
mod handle;
mod llm_request_invoke;
pub(crate) mod log;
mod phases;
mod public_events;
pub(in crate::v2) use public_events::publish as publish_public_event;
mod reply_events_invoke;
mod session_append_invoke;
mod stop_state;
mod tool_batch;
mod tool_execution_invoke;
mod tool_runtime;

pub use agent_runtime_contracts::execution_and_scheduling::{
    Continuation, LoopLimits, LoopPayload, LoopTurn, Phase, PhaseResult,
};
pub use agent_runtime_contracts::services::execution_and_scheduling::events::{
    LoopContinuationWaterfall, LoopLifecycleWaterfall, LoopPhaseWaterfall, LoopStageEvent,
};
pub use agent_runtime_contracts::services::execution_and_scheduling::{
    LoopContinuationInput, LoopLifecycleHook, LoopLifecycleStage, LoopPhaseHook, LoopStage,
    LoopStageNotification,
};
pub use context::LoopContext;
use decision::{TurnCheck, TurnDecision};
pub use engine::{LoopEngine, ToolProgressSite, ToolProgressSites};
pub use extensions::{HookFuture, LoopExtension};
pub use handle::DefaultLoopHandle;
pub use log::LOG_TARGET;
use stop_state::StopState;

/// 默认 Loop 的具体工厂类型。
pub type DefaultLoopFactory = LoopEngine;
