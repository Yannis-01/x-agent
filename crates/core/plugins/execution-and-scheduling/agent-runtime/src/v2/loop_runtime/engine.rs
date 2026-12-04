//! 装配 Loop，编排每轮阶段、Finalize 和续推。

use super::{
    DefaultLoopHandle, LoopContext, LoopContinuationInput, LoopContinuationWaterfall,
    LoopExtension, LoopLifecycleHook, LoopLifecycleStage, LoopLifecycleWaterfall, LoopLimits,
    LoopStage, LoopStageEvent, LoopStageNotification,
};
use crate::v2::conversation_history::ConversationHistory;
use agent_runtime_contracts::execution_and_scheduling::{
    Continuation, ErrorPhase, LoopCreateError, LoopErrorReason, LoopInput,
};
use agent_runtime_contracts::services::execution_and_scheduling::LoopFactory;
use cordis_plugin_sdk::PluginRunContext;
use std::sync::Arc;

/// 复用已装配的阶段服务和扩展，每次创建句柄时重新绑定 Run。
#[derive(Clone)]
pub struct LoopEngine {
    pub(super) extensions: Vec<Arc<dyn LoopExtension>>,
    pub(super) limits: LoopLimits,
    /// Loop 所处 Cordis 宿主的运行上下文；创建句柄时按值复制，未注入时为 `None`。
    pub(super) plugin_ctx: Option<PluginRunContext>,
    pub(super) conversation_history: Option<ConversationHistory>,
}
impl Default for LoopEngine {
    fn default() -> Self {
        Self::new()
    }
}
impl LoopEngine {
    pub fn new() -> Self {
        Self {
            extensions: Vec::new(),
            limits: LoopLimits::default(),
            plugin_ctx: None,
            conversation_history: None,
        }
    }
    /// 设置新建 Run 使用的预算，计数在各个 Run 内独立。
    pub fn with_limits(mut self, limits: LoopLimits) -> Self {
        self.limits = limits;
        self
    }
    /// 按优先级注册扩展，同一优先级保持原注册顺序。
    pub fn with_extension(mut self, extension: Arc<dyn LoopExtension>) -> Self {
        self.extensions.push(extension);
        self.extensions.sort_by_key(|e| e.priority());
        self
    }
    pub(crate) fn with_conversation_history(mut self, history: ConversationHistory) -> Self {
        self.conversation_history = Some(history);
        self
    }
    /// 绑定 Loop 所处 Cordis 宿主的运行上下文；之后创建的每个句柄都携带它。
    pub fn with_plugin_ctx(mut self, plugin_ctx: PluginRunContext) -> Self {
        self.plugin_ctx = Some(plugin_ctx);
        self
    }
}

impl LoopFactory for LoopEngine {
    type Handle = DefaultLoopHandle;

    fn create(&self, input: LoopInput) -> Result<Self::Handle, LoopCreateError> {
        Ok(DefaultLoopHandle::new(input, self.clone()))
    }
}

impl LoopEngine {
    pub(super) fn emit_stage(&self, ctx: &LoopContext, stage: LoopStage) {
        let Some(plugin_ctx) = self.plugin_ctx.as_ref() else {
            return;
        };
        let turn_id = match stage {
            LoopStage::LoopStart | LoopStage::LoopEnd { .. } => None,
            _ => Some(ctx.current_turn.summary.turn_id.clone()),
        };
        let _ = plugin_ctx.emit::<LoopStageEvent>(LoopStageNotification {
            session_id: ctx.input.session_id.clone(),
            run_id: ctx.run_id().clone(),
            turn_id,
            stage,
        });
    }

    pub(super) async fn lifecycle_waterfall(
        &self,
        ctx: &mut LoopContext,
        stage: LoopLifecycleStage,
    ) {
        let Some(plugin_ctx) = self.plugin_ctx.as_ref() else {
            return;
        };
        use LoopLifecycleStage::*;
        let args = LoopLifecycleHook {
            session_id: ctx.input.session_id.clone(),
            run_id: ctx.run_id().clone(),
            turn_id: matches!(stage, BeforeTurnStart | AfterTurnEnd)
                .then(|| ctx.current_turn.summary.turn_id.clone()),
            stage,
            payload: ctx.payload.clone(),
        };
        match plugin_ctx
            .waterfall::<LoopLifecycleWaterfall, _, _>(args, |args| async move { Ok(args.payload) })
            .await
        {
            Ok(payload) => ctx.payload = payload,
            Err(error) => {
                let (phase, reason) = match stage {
                    BeforeLoopStart => (ErrorPhase::LoopStart, LoopErrorReason::BeforeHook),
                    BeforeTurnStart => (ErrorPhase::TurnStart, LoopErrorReason::BeforeHook),
                    AfterTurnEnd => (ErrorPhase::TurnEnd, LoopErrorReason::AfterHook),
                    BeforeLoopEnd => (ErrorPhase::LoopEnd, LoopErrorReason::BeforeHook),
                };
                ctx.record_error(phase, reason, error.to_string());
                ctx.fatal = true;
            }
        }
    }

    /// 开启新一轮前与取消操作共用控制锁，避免已受理取消后再启动续推。
    pub(super) async fn run_turns(&self, ctx: &mut LoopContext, handle: &DefaultLoopHandle) {
        if ctx.stopped() {
            return;
        }
        self.lifecycle_waterfall(ctx, LoopLifecycleStage::BeforeLoopStart)
            .await;
        self.emit_stage(ctx, LoopStage::LoopStart);
        if ctx.fatal {
            return;
        }
        loop {
            if !handle.try_open_turn(ctx) {
                break;
            }
            self.run_turn(ctx).await;
            let again = if ctx.fatal || ctx.stopped() {
                false
            } else {
                let next = self.continuation(ctx).await;
                let again = next.is_continue;
                ctx.record_continuation(next);
                if !again && ctx.recoverable {
                    ctx.fatal = true;
                }
                again
            };
            ctx.current_turn = Default::default();
            if !again {
                break;
            }
            tokio::task::yield_now().await;
        }
    }

    async fn continuation(&self, ctx: &mut LoopContext) -> Continuation {
        if self.plugin_ctx.is_none() {
            return Continuation::default();
        }
        let input = LoopContinuationInput {
            session_id: ctx.input.session_id.clone(),
            run_id: ctx.run_id().clone(),
            turn: ctx.current_turn().clone(),
            turn_count: ctx.turns().len(),
            tool_call_count: ctx.current_turn.tool_calls.len(),
            error: None,
        };
        let result = self
            .plugin_ctx
            .as_ref()
            .unwrap()
            .waterfall::<LoopContinuationWaterfall, _, _>(input, |_| async {
                Ok(Continuation::default())
            })
            .await;
        match result {
            Ok(decision) => decision,
            Err(error) => {
                ctx.record_error(
                    ErrorPhase::Continuation,
                    LoopErrorReason::ContinuationFailed,
                    error.to_string(),
                );
                ctx.fatal = true;
                Continuation::default()
            }
        }
    }

    /// 已开启的 Turn 始终发出 TurnEnd 并完成结算。
    async fn run_turn(&self, ctx: &mut LoopContext) {
        self.turn_start(ctx).await;
        self.run_context_assembly(ctx).await;
        self.run_llm_request(ctx).await;
        self.run_tool_execution(ctx).await;
        self.turn_end(ctx).await;
        self.finalize(ctx).await;
    }

    async fn turn_start(&self, ctx: &mut LoopContext) {
        self.lifecycle_waterfall(ctx, LoopLifecycleStage::BeforeTurnStart)
            .await;
        for ext in &self.extensions {
            if ctx.fatal || ctx.stopped() {
                break;
            }
            if let Err(e) = ext.turn_start(ctx).await {
                ctx.record_error(ErrorPhase::TurnStart, LoopErrorReason::BeforeHook, e);
                ctx.fatal = true;
                break;
            }
        }
        self.emit_stage(ctx, LoopStage::TurnStart);
    }

    async fn turn_end(&self, ctx: &mut LoopContext) {
        ctx.check_final_budget();
        ctx.current_turn.summary.stop_reason = ctx.report.stop_reason.clone();
        ctx.current_turn.summary.succeeded =
            ctx.current_turn.summary.errors.is_empty() && !ctx.stopped();
        for ext in &self.extensions {
            if let Err(e) = ext.turn_end(ctx).await {
                ctx.record_error(ErrorPhase::TurnEnd, LoopErrorReason::AfterHook, e);
                ctx.fatal = true;
            }
        }
        self.emit_stage(ctx, LoopStage::TurnEnd);
        self.lifecycle_waterfall(ctx, LoopLifecycleStage::AfterTurnEnd)
            .await;
    }

    async fn finalize(&self, ctx: &mut LoopContext) {
        let mut complete = true;
        for ext in &self.extensions {
            if let Err(e) = ext.finalize(ctx).await {
                ctx.record_error(ErrorPhase::Finalize, LoopErrorReason::FinalizeIncomplete, e);
                complete = false;
                ctx.fatal = true;
            }
        }
        ctx.current_turn.summary.finalize_complete = complete;
        ctx.check_final_budget();
        ctx.current_turn.summary.succeeded =
            ctx.current_turn.summary.errors.is_empty() && !ctx.stopped();
        ctx.current_turn.summary.stop_reason = ctx.report.stop_reason.clone();
        ctx.remember_model_exchange();
        ctx.report.turns.push(ctx.current_turn.summary.clone());
        ctx.history.push(std::mem::take(&mut ctx.payload.turn));
        self.emit_stage(
            ctx,
            LoopStage::Finalized {
                finalize_complete: ctx.current_turn.summary.finalize_complete,
                succeeded: ctx.current_turn.summary.succeeded,
                stop_reason: ctx.current_turn.summary.stop_reason.clone(),
            },
        );
    }
}
