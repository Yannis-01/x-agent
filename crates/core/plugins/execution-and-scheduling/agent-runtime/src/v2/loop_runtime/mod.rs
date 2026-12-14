//! 为每次 Run 创建单独句柄，处理业务执行、取消受理和报告结算。

mod context;
mod context_assembly_invoke;
mod continuation_input;
mod decision;
mod engine;
mod extensions;
mod handle;
mod llm;
mod llm_request_invoke;
pub(crate) mod log;
mod phases;
mod prompt_waterfall;
mod public_events;
mod reply_events_invoke;
mod session_append_invoke;
mod stop_state;
mod tool_batch;
mod tool_execution_invoke;
mod tool_runtime;
mod turn;

use agent_runtime_contracts::execution_and_scheduling::LoopInput;
pub use agent_runtime_contracts::execution_and_scheduling::{
    Continuation, InputOrigin, LoopLimits, LoopPayload, LoopTurn, Phase, PhaseResult,
};
pub use agent_runtime_contracts::services::execution_and_scheduling::events::{
    LoopContinuationWaterfall, LoopLifecycleWaterfall, LoopPhaseWaterfall, LoopPromptWaterfall,
    LoopStageEvent,
};
pub use agent_runtime_contracts::services::execution_and_scheduling::{
    LoopContinuationInput, LoopLifecycleHook, LoopLifecycleStage, LoopPhaseHook, LoopStage,
    LoopStageNotification,
};
pub use context::LoopContext;
use decision::{TurnCheck, TurnDecision};
pub use engine::{LOOP_NOTICE_EXTRAS_KEY, LoopEngine};
pub use extensions::{HookFuture, LoopExtension};
pub use handle::DefaultLoopHandle;
pub use log::LOG_TARGET;
pub use session_append_invoke::LOOP_NOTICE_META_KEY;
use stop_state::StopState;

/// 默认 Loop 的具体工厂类型。
pub type DefaultLoopFactory = LoopEngine;

/// 本次运行发起的调用能否把工作转到后台。
///
/// 由工具策略里的 `allow_background` 决定：派发层对后台与继承型 fork 子代理写
/// `Some(false)`，同步子代理、主代理与其他来源都不声明（按允许处理）。关闭之后工具既不
/// 接受显式的后台请求，也不会在超时后自动转后台。
fn allow_background(input: &LoopInput) -> bool {
    input
        .agent_context
        .presenter
        .tool_policy
        .as_ref()
        .and_then(|policy| policy.allow_background)
        .unwrap_or(true)
}

#[cfg(test)]
#[path = "../../../tests/unit/v2/loop_runtime/allow_background.rs"]
mod allow_background_tests;
