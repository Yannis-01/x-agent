//! Compatibility port for the v2 Loop lifecycle, phase and continuation
//! extension points. The state machine owns durable execution; this port owns
//! Cordis-independent delivery of the existing extension contracts.

use std::sync::Arc;

use agent_runtime_contracts::execution_and_scheduling::{
    AgentContext, Continuation, LoopPayload, StopReason, TurnSummary, UsageSummary,
};
use agent_runtime_contracts::services::execution_and_scheduling::{
    LoopContinuationInput, LoopLifecycleHook, LoopPhaseHook, LoopStage,
};
use core_contracts::agent_kernel::RunId;
use core_contracts::{SessionId, TurnId};
use futures_util::future::BoxFuture;

/// Host binding needed by the legacy LoopPayload. It is runtime context, not
/// model input and not part of the durable RunBinding digest.
#[derive(Clone, Debug)]
pub struct LoopHostContext {
    /// 会话标识（公开事件 session 绑定）。
    pub session_id: SessionId,
    /// 内核 Run 标识。
    pub run_id: RunId,
    /// 与本次 Run 对应的公开用户消息编号。
    pub input_message_id: Option<String>,
    /// 会话归属的工作区作用域（公开事件 workspace 绑定）；None 表示宿主未绑定。
    pub workspace: Option<String>,
    /// 旧 LoopPayload 所需的宿主 AgentContext。
    pub agent_context: Arc<AgentContext>,
}

/// Runtime-owned lookup of legacy host context for one logical Turn.
pub trait LoopHostContexts: Send + Sync {
    /// 取一个逻辑 Turn 的宿主上下文（若已登记）。
    fn context_for(&self, turn_id: &TurnId, run_id: &RunId) -> Option<LoopHostContext>;
    /// 登记一个 Turn 的宿主上下文。
    fn register(&self, context: LoopHostContext, turn_id: TurnId);
    /// 移除一个 Run 的宿主上下文。
    fn remove(&self, run_id: &RunId);
}

/// Observable state used to project the existing LoopPayload and TurnSummary.
#[derive(Clone, Debug, Default)]
pub struct LoopHookSnapshot {
    /// 投影的旧 LoopPayload。
    pub payload: LoopPayload,
    /// 投影的 TurnSummary。
    pub summary: TurnSummary,
    /// 投影的用量摘要。
    pub usage: UsageSummary,
}

/// Result of a legacy extension boundary. Payload replacements affect only
/// work that has not yet been submitted; committed facts remain immutable.
#[derive(Clone, Debug, Default)]
pub struct LoopHookDecision {
    /// 扩展边界返回的（可能替换的）payload。
    pub payload: LoopPayload,
    /// 扩展请求的停止原因（若有）。
    pub stop: Option<StopReason>,
}

/// Delivery of the existing v2 extension contracts.
pub trait LoopHooks: Send + Sync {
    /// 投递生命周期 waterfall（BeforeLoopStart/BeforeTurnStart/AfterTurnEnd/BeforeLoopEnd/LoopEnd）。
    fn lifecycle<'a>(
        &'a self,
        hook: LoopLifecycleHook,
    ) -> BoxFuture<'a, Result<LoopHookDecision, String>>;
    /// 投递阶段 waterfall。
    fn phase<'a>(&'a self, hook: LoopPhaseHook) -> BoxFuture<'a, Result<LoopHookDecision, String>>;
    /// 投递续推 waterfall，返回续推决定。
    fn continuation<'a>(
        &'a self,
        input: LoopContinuationInput,
    ) -> BoxFuture<'a, Result<Continuation, String>>;
    /// 投递阶段通知事件（只读，无返回）。
    fn stage<'a>(
        &'a self,
        stage: LoopStage,
        context: LoopHostContext,
        turn_id: Option<TurnId>,
    ) -> BoxFuture<'a, ()>;
}

/// No-op hooks for embedders that do not host the v2 extension contracts.
#[derive(Default)]
pub struct NoopLoopHooks;

impl LoopHooks for NoopLoopHooks {
    fn lifecycle<'a>(
        &'a self,
        hook: LoopLifecycleHook,
    ) -> BoxFuture<'a, Result<LoopHookDecision, String>> {
        Box::pin(async move {
            Ok(LoopHookDecision {
                payload: hook.payload,
                stop: None,
            })
        })
    }
    fn phase<'a>(&'a self, hook: LoopPhaseHook) -> BoxFuture<'a, Result<LoopHookDecision, String>> {
        Box::pin(async move {
            Ok(LoopHookDecision {
                payload: hook.payload,
                stop: None,
            })
        })
    }
    fn continuation<'a>(
        &'a self,
        _input: LoopContinuationInput,
    ) -> BoxFuture<'a, Result<Continuation, String>> {
        Box::pin(async { Ok(Continuation::default()) })
    }
    fn stage<'a>(
        &'a self,
        _stage: LoopStage,
        _context: LoopHostContext,
        _turn_id: Option<TurnId>,
    ) -> BoxFuture<'a, ()> {
        Box::pin(async {})
    }
}
