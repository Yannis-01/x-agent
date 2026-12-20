//! 装配 Loop，编排每轮阶段、Finalize 和续推。

use super::{
    DefaultLoopHandle, LoopContext, LoopContinuationInput, LoopContinuationWaterfall,
    LoopExtension, LoopLifecycleHook, LoopLifecycleStage, LoopLifecycleWaterfall, LoopStage,
    LoopStageEvent, LoopStageNotification, TurnCheck, TurnDecision, llm::LlmOutcome,
};
use crate::v2::envelope::envelope;
use agent_runtime_contracts::execution_and_scheduling::{
    Continuation, ErrorPhase, LoopCreateError, LoopErrorReason, LoopInput, LoopOutcome, StopReason,
};
use agent_runtime_contracts::services::execution_and_scheduling::LoopFactory;
use cordis_plugin_sdk::{Event as _, PluginRunContext};
use std::{sync::Arc, time::Instant};
use tool_execution_contracts::ToolAuthority;

/// `LoopPayload.extras` 里约定给轮间通知使用的键。
///
/// 监听器把一条要在下一个 Turn 开始前写入会话的消息正文放在这个键下；Loop 取走后写入会话，
/// 之后这个键不再出现。正文原样写入；一次只保留最后设置的正文。
pub const LOOP_NOTICE_EXTRAS_KEY: &str = "loop.notice";

/// 复用已装配的阶段服务和扩展，每次创建句柄时重新绑定 Run。
///
/// 限额不在这里配置：每次 Run 的限额随它的输入给出（`LoopInput.limits`）。
#[derive(Clone)]
pub struct LoopEngine {
    pub(super) extensions: Vec<Arc<dyn LoopExtension>>,
    /// Loop 所处 Cordis 宿主的运行上下文；创建句柄时按值复制，未注入时为 `None`。
    pub(super) plugin_ctx: Option<PluginRunContext>,
    /// 宿主签发的工具权限域；工具目录查询与调用按它的根作用域发起。
    /// 未注入时不访问 Tool Runtime，只保留内置工具。
    pub(super) tool_authority: Option<Arc<ToolAuthority>>,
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
            plugin_ctx: None,
            tool_authority: None,
        }
    }
    /// 安装接管确认，保证优先于其他扩展。
    pub(crate) fn with_input_confirmation(mut self, extension: Arc<dyn LoopExtension>) -> Self {
        self.extensions.insert(0, extension);
        self
    }

    /// 按优先级注册扩展，同一优先级保持原注册顺序。
    pub fn with_extension(mut self, extension: Arc<dyn LoopExtension>) -> Self {
        self.extensions.push(extension);
        self.extensions.sort_by_key(|e| e.priority());
        self
    }
    /// 绑定宿主签发的工具权限域；工具目录查询与调用都按它发起。
    ///
    /// 未注入时不访问 Tool Runtime，模型发起的每个工具调用都按不支持的工具拒绝。
    pub fn with_tool_authority(mut self, authority: Arc<ToolAuthority>) -> Self {
        self.tool_authority = Some(authority);
        self
    }
    /// 绑定 Loop 所处 Cordis 宿主的运行上下文；之后创建的每个句柄都携带它。
    pub fn with_plugin_ctx(mut self, plugin_ctx: PluginRunContext) -> Self {
        self.plugin_ctx = Some(plugin_ctx);
        self
    }
}

impl LoopEngine {
    /// 通知事件发布失败只记一条调试日志；事件发布失败不影响运行。
    pub(super) fn report_emit_failure(
        event: &'static str,
        emitted: Result<(), cordis_plugin_sdk::DispatchError>,
    ) {
        if let Err(error) = emitted {
            tracing::debug!(
                target: super::LOG_TARGET,
                event,
                error = ?error,
                "runtime_event_emit_failed"
            );
        }
    }
}

impl LoopFactory for LoopEngine {
    type Handle = DefaultLoopHandle;

    fn create(&self, input: LoopInput) -> Result<Self::Handle, LoopCreateError> {
        // 公开事件的归属由总线在接收侧按会话目录解析；运行时不再持有事件作用域。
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
            _ => ctx
                .open_turn_context()
                .map(|turn| turn.summary.turn_id.clone()),
        };
        let _ = plugin_ctx.emit::<LoopStageEvent>(envelope(
            LoopStageEvent::NAME,
            ctx.input.session_id.to_string(),
            LoopStageNotification {
                session_id: ctx.input.session_id.clone(),
                run_id: ctx.run_id().clone(),
                turn_id,
                stage,
            },
        ));
    }

    /// 执行一个生命周期 waterfall；返回后读取停止信号，出错时只记录错误。
    ///
    /// 运行开始前出错时还没有可以结算的轮次，所以直接登记失败。
    pub(super) async fn lifecycle_waterfall(
        &self,
        ctx: &mut LoopContext,
        stage: LoopLifecycleStage,
    ) {
        if let Some(plugin_ctx) = self.plugin_ctx.as_ref() {
            let args = LoopLifecycleHook {
                session_id: ctx.input.session_id.clone(),
                run_id: ctx.run_id().clone(),
                turn_id: matches!(
                    stage,
                    LoopLifecycleStage::BeforeTurnStart | LoopLifecycleStage::AfterTurnEnd
                )
                .then(|| ctx.turn().summary.turn_id.clone()),
                stage,
                payload: ctx.lifecycle_payload(),
                // 到此刻为止本次 Run 的累计用量；刚结算的 Turn 的用量只在 Turn 结束后有值。
                run_usage: ctx.usage().clone(),
                turn_usage: (stage == LoopLifecycleStage::AfterTurnEnd)
                    .then(|| ctx.turn().summary.usage.clone()),
            };
            let started = Instant::now();
            tracing::debug!(
                target: super::LOG_TARGET,
                waterfall = LoopLifecycleWaterfall::NAME,
                run_id = %ctx.run_id(),
                stage = ?stage,
                "loop_waterfall_started"
            );
            match plugin_ctx
                .waterfall::<LoopLifecycleWaterfall, _, _>(
                    args,
                    |args| async move { Ok(args.payload) },
                )
                .await
            {
                Ok(payload) => {
                    tracing::debug!(
                        target: super::LOG_TARGET,
                        waterfall = LoopLifecycleWaterfall::NAME,
                        run_id = %ctx.run_id(),
                        stage = ?stage,
                        elapsed_ms = started.elapsed().as_millis() as u64,
                        "loop_waterfall_completed"
                    );
                    ctx.adopt_payload(payload);
                }
                Err(error) => {
                    tracing::debug!(
                        target: super::LOG_TARGET,
                        waterfall = LoopLifecycleWaterfall::NAME,
                        run_id = %ctx.run_id(),
                        stage = ?stage,
                        elapsed_ms = started.elapsed().as_millis() as u64,
                        "loop_waterfall_failed"
                    );
                    self.record_hook_error(ctx, stage, error.to_string());
                }
            }
        }
        self.take_stop_signal(ctx);
    }

    /// 记录生命周期 waterfall 的错误；运行开始前出错时直接登记失败。
    fn record_hook_error(&self, ctx: &mut LoopContext, stage: LoopLifecycleStage, error: String) {
        let (phase, reason) = match stage {
            LoopLifecycleStage::BeforeLoopStart => {
                (ErrorPhase::LoopStart, LoopErrorReason::BeforeHook)
            }
            LoopLifecycleStage::BeforeTurnStart => {
                (ErrorPhase::TurnStart, LoopErrorReason::BeforeHook)
            }
            LoopLifecycleStage::AfterTurnEnd => (ErrorPhase::TurnEnd, LoopErrorReason::AfterHook),
            LoopLifecycleStage::BeforeLoopEnd => (ErrorPhase::LoopEnd, LoopErrorReason::BeforeHook),
        };
        ctx.record_error(phase, reason, error);
        if stage == LoopLifecycleStage::BeforeLoopStart {
            ctx.fail();
        }
    }

    /// 按固定顺序调度轮次：每轮结算后先检查停止条件，出错或模型没有工具调用时询问扩展是否继续。
    pub(super) async fn run_turns(&self, ctx: &mut LoopContext, handle: &DefaultLoopHandle) {
        if ctx.blocked() {
            return;
        }
        // A handed-off Ask is already past the loop and turn pre-hooks.
        let pending = self.has_saved_approval(ctx);
        if !pending {
            if !self.run_prompt_waterfall(ctx).await {
                return;
            }
            self.lifecycle_waterfall(ctx, LoopLifecycleStage::BeforeLoopStart)
                .await;
            self.take_stop_signal(ctx);
        }
        self.emit_stage(ctx, LoopStage::LoopStart);
        use super::session_append_invoke::InputWrite;
        let write = self.append_user_input(ctx).await;
        if pending != ctx.internal.resumed_call.is_some() {
            ctx.internal.input_uncertain = true;
            self.invalidate_approval(ctx);
            return;
        }
        if matches!(write, InputWrite::Failed) {
            return;
        }
        for ext in &self.extensions {
            if let Err(error) = ext
                .input_accepted(ctx, matches!(write, InputWrite::Restored))
                .await
            {
                ctx.record_error(ErrorPhase::LoopStart, LoopErrorReason::AfterHook, error);
                ctx.fail();
                return;
            }
        }
        loop {
            if !handle.try_open_turn(ctx) {
                break;
            }
            // 上一轮结束后监听器请求的通知在下一轮开始前写入。走到这里说明这一轮确实会开始：
            // 设置通知的那一轮是最后一轮时，没有下一轮，通知不写入。
            self.append_notice(ctx).await;
            self.run_turn(ctx).await;
            let check = self.check_turn_end(ctx);
            let decision = match check {
                TurnCheck::Decided(decision) => decision,
                TurnCheck::Ask { fails } => self.settle_turn_by_continuation(ctx, fails).await,
            };
            // 以失败结束的运行统一在这里登记，无论失败来自哪一条判定。
            if decision == TurnDecision::Stop(LoopOutcome::Failed) {
                ctx.control.stop.lock().unwrap().fail();
            }
            ctx.release_turn();
            match decision {
                TurnDecision::NextTurn => {}
                TurnDecision::Stop(_) => break,
            }
            tokio::task::yield_now().await;
        }
    }

    /// 结算后向续推扩展询问是否继续；扩展要求继续时安排下一轮，否则按本轮是否出错结束运行。
    /// 以失败结束的运行由轮次调度统一登记失败。
    ///
    /// 用量未知（流被中止、上游报错没有 usage）不短路为失败：此时错误已经明确，是否重试
    /// 属于业务扩展的策略（响应式压缩、复读检测各自限次），引擎只负责执行决定。没有明确
    /// 错误时，用量未知已在预算检查里登记为停止原因。
    pub(super) async fn settle_turn_by_continuation(
        &self,
        ctx: &mut LoopContext,
        fails: bool,
    ) -> TurnDecision {
        // 用量未知不构成直接失败的理由：扩展拒绝继续时仍按失败结束，本轮的明确错误保留在
        // 轮次与运行记录里。
        let decision = self.ask_for_continuation(ctx).await;
        if !decision.is_continue {
            return if fails {
                TurnDecision::Stop(LoopOutcome::Failed)
            } else {
                TurnDecision::Stop(LoopOutcome::Completed)
            };
        }
        match self.begin_continuation(ctx, &decision).await {
            Ok(next) => next,
            Err(error) => {
                ctx.record_error(
                    ErrorPhase::Continuation,
                    LoopErrorReason::ContinuationFailed,
                    error,
                );
                TurnDecision::Stop(LoopOutcome::Failed)
            }
        }
    }

    /// 安排下一次继续；会超出续推次数上限时改为按预算停止。
    ///
    /// 扩展附带了追加输入时，先把它写入会话；写入失败时返回错误，运行以失败结束。
    async fn begin_continuation(
        &self,
        ctx: &mut LoopContext,
        decision: &Continuation,
    ) -> Result<TurnDecision, String> {
        if continuation_budget_exhausted(ctx) {
            ctx.stop(StopReason::MaxContinuations);
            return Ok(TurnDecision::Stop(LoopOutcome::Stopped));
        }
        self.append_continuation_input(ctx, decision).await?;
        Ok(TurnDecision::NextTurn)
    }

    /// 调用续推 waterfall，返回扩展的决定；waterfall 自身出错时按不继续处理。
    /// 没有宿主上下文时不调用任何监听器，按不继续记录。
    async fn ask_for_continuation(&self, ctx: &mut LoopContext) -> Continuation {
        let Some(plugin_ctx) = self.plugin_ctx.as_ref() else {
            let decision = Continuation::default();
            ctx.record_decision(decision.clone());
            return decision;
        };
        let input = LoopContinuationInput {
            session_id: ctx.input.session_id.clone(),
            run_id: ctx.run_id().clone(),
            turn: ctx.turn().summary.clone(),
            turn_count: ctx.turns().len(),
            tool_call_count: ctx.turn().tools.calls.len(),
            error: ctx.turn_error().cloned(),
        };
        let started = Instant::now();
        tracing::debug!(
            target: super::LOG_TARGET,
            waterfall = LoopContinuationWaterfall::NAME,
            run_id = %ctx.run_id(),
            "loop_waterfall_started"
        );
        let result = plugin_ctx
            .waterfall::<LoopContinuationWaterfall, _, _>(input, |_| async {
                Ok(Continuation::default())
            })
            .await;
        let outcome = match result {
            Ok(decision) => {
                let has_input = decision
                    .input
                    .as_ref()
                    .is_some_and(|input| !input.is_empty());
                tracing::debug!(
                    target: super::LOG_TARGET,
                    waterfall = LoopContinuationWaterfall::NAME,
                    run_id = %ctx.run_id(),
                    elapsed_ms = started.elapsed().as_millis() as u64,
                    outcome = "completed",
                    is_continue = decision.is_continue,
                    source = %decision.source,
                    reason = %decision.reason,
                    has_input,
                    "loop_waterfall_finished"
                );
                Ok(decision)
            }
            Err(error) => {
                tracing::debug!(
                    target: super::LOG_TARGET,
                    waterfall = LoopContinuationWaterfall::NAME,
                    run_id = %ctx.run_id(),
                    elapsed_ms = started.elapsed().as_millis() as u64,
                    outcome = "failed",
                    "loop_waterfall_finished"
                );
                Err(error)
            }
        };
        match outcome {
            Ok(decision) => {
                ctx.record_decision(decision.clone());
                decision
            }
            Err(error) => {
                ctx.record_error(
                    ErrorPhase::Continuation,
                    LoopErrorReason::ContinuationFailed,
                    error.to_string(),
                );
                Continuation::default()
            }
        }
    }

    /// 读取 waterfall 监听器写入的停止信号，登记为扩展要求的停止，然后清空信号。
    pub(super) fn take_stop_signal(&self, ctx: &mut LoopContext) {
        if let Some(signal) = ctx.payload.stop_signal.take() {
            ctx.stop(signal.stop_reason);
        }
    }

    /// 已开启的 Turn 始终发出 TurnEnd 并完成结算。
    ///
    /// 结算结束后取走监听器为下一轮请求的轮间通知：它只在还有下一轮时写入。
    async fn run_turn(&self, ctx: &mut LoopContext) {
        if let Some(call) = ctx.internal.resumed_call.take() {
            ctx.turn_mut().tools.calls.push(call);
            self.resume_tool_execution(ctx).await;
        } else {
            self.run_fresh_turn(ctx).await;
        }
        if ctx.internal.handed_off {
            ctx.archive_turn();
            return;
        }
        self.turn_end(ctx).await;
        self.finalize(ctx).await;
        ctx.pending_notice = ctx.payload.extras.remove(LOOP_NOTICE_EXTRAS_KEY);
    }

    async fn run_fresh_turn(&self, ctx: &mut LoopContext) {
        self.turn_start(ctx).await;
        self.run_context_assembly(ctx).await;
        self.run_llm_request(ctx).await;
        let has_calls = ctx
            .turn()
            .llm
            .outcome
            .as_ref()
            .is_some_and(LlmOutcome::has_tool_calls);
        if ctx.turn_error().is_some() || !has_calls {
            self.skip_tool_execution(ctx);
        } else {
            self.run_tool_execution(ctx).await;
        }
    }

    async fn turn_start(&self, ctx: &mut LoopContext) {
        for ext in &self.extensions {
            if let Err(error) = ext.before_turn_collect(ctx).await {
                ctx.record_error(ErrorPhase::TurnStart, LoopErrorReason::BeforeHook, error);
                ctx.fail();
                return;
            }
        }
        self.lifecycle_waterfall(ctx, LoopLifecycleStage::BeforeTurnStart)
            .await;
        self.take_stop_signal(ctx);
        for ext in &self.extensions {
            if let Err(error) = ext.after_turn_collect(ctx).await {
                ctx.record_error(ErrorPhase::TurnStart, LoopErrorReason::BeforeHook, error);
                ctx.fail();
                return;
            }
        }
        for ext in &self.extensions {
            if ctx.blocked() {
                break;
            }
            if let Err(e) = ext.turn_start(ctx).await {
                ctx.record_error(ErrorPhase::TurnStart, LoopErrorReason::BeforeHook, e);
                break;
            }
        }
        self.emit_stage(ctx, LoopStage::TurnStart);
    }

    async fn turn_end(&self, ctx: &mut LoopContext) {
        for ext in &self.extensions {
            if let Err(e) = ext.turn_end(ctx).await {
                ctx.record_error(ErrorPhase::TurnEnd, LoopErrorReason::AfterHook, e);
            }
        }
        self.emit_stage(ctx, LoopStage::TurnEnd);
        self.lifecycle_waterfall(ctx, LoopLifecycleStage::AfterTurnEnd)
            .await;
        self.take_stop_signal(ctx);
    }

    /// 结算一个已开启的轮次：运行结算钩子、检查预算、填写轮次记录并归档。
    ///
    /// 结算钩子失败只记录错误，是否重试由结算后的判定决定。
    async fn finalize(&self, ctx: &mut LoopContext) {
        let mut complete = true;
        for ext in &self.extensions {
            if let Err(e) = ext.finalize(ctx).await {
                ctx.record_error(ErrorPhase::Finalize, LoopErrorReason::FinalizeIncomplete, e);
                complete = false;
            }
        }
        // 放在扩展钩子之后：在钩子里才被受理的中止（见 tests/loop.rs 的
        // `late_abort_in_finalize_returns_interrupted`）同样要留下终止说明。
        self.append_interruption_notice(ctx).await;
        ctx.turn_mut().summary.finalize_complete = complete;
        ctx.check_final_budget();
        self.record_turn_outcome(ctx);
        let (succeeded, stop_reason) = {
            let summary = &ctx.turn().summary;
            (summary.succeeded, summary.stop_reason.clone())
        };
        ctx.archive_turn();
        self.emit_stage(
            ctx,
            LoopStage::Finalized {
                finalize_complete: complete,
                succeeded,
                stop_reason,
            },
        );
    }

    /// 按停止状态填写轮次记录；轮次记录只描述本轮发生的事。
    fn record_turn_outcome(&self, ctx: &mut LoopContext) {
        let (interrupted, stop_reason) = {
            let state = ctx.control.stop.lock().unwrap();
            (state.interrupted(), state.stop_reason().cloned())
        };
        let succeeded =
            !interrupted && stop_reason.is_none() && ctx.turn().summary.errors.is_empty();
        let summary = &mut ctx.turn_mut().summary;
        summary.succeeded = succeeded;
        // 被中断的轮次不写停止原因；中断是运行级的结果，不是某一种停止原因。
        summary.stop_reason = if interrupted { None } else { stop_reason };
    }
}

/// 返回再开启一轮是否会超出续推次数上限。
fn continuation_budget_exhausted(ctx: &LoopContext) -> bool {
    let opening = ctx.turns().len() + 1;
    ctx.limits()
        .max_continuations
        .is_some_and(|limit| opening > limit as usize + 1)
}
