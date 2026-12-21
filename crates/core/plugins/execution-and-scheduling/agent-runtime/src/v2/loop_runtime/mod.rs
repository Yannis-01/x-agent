//! 为每次 Run 创建单独句柄，处理业务执行、取消受理和报告结算。

mod context;
mod engine;
mod extension;
mod handle;
mod model;
mod phases;
mod policy;
mod recovery;
mod runner;
mod session;
mod support;
mod tools;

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
pub use engine::{LOOP_NOTICE_EXTRAS_KEY, LoopEngine};
pub use extension::{HookFuture, LoopExtension};
pub use handle::DefaultLoopHandle;
pub use session::settlement::LOOP_NOTICE_META_KEY;
pub use support::log::LOG_TARGET;

/// 默认 Loop 的具体工厂类型。
pub type DefaultLoopFactory = LoopEngine;

#[cfg(test)]
#[path = "../../../tests/unit/v2/loop_runtime/allow_background.rs"]
mod allow_background_tests;
