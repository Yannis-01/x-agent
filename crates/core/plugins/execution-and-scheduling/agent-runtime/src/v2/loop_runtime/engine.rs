//! 装配 Loop，编排每轮阶段、Finalize 和续推。

use super::{
    DefaultLoopHandle, LoopContext, LoopContinuationInput, LoopContinuationWaterfall,
    LoopExtension, LoopLifecycleHook, LoopLifecycleStage, LoopLifecycleWaterfall, LoopLimits,
    LoopStage, LoopStageEvent, LoopStageNotification, TurnCheck, TurnDecision,
};
use crate::v2::envelope::envelope;
use agent_runtime_contracts::execution_and_scheduling::{
    Continuation, ErrorPhase, LoopCreateError, LoopErrorReason, LoopInput, LoopOutcome, StopReason,
};
use agent_runtime_contracts::services::execution_and_scheduling::LoopFactory;
use cordis_plugin_sdk::{Event as _, PluginRunContext};
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
};
use tool_execution_contracts::ToolAuthority;

/// Where a running tool call appears in the model reply, keyed by call id. The
/// progress listener uses it to address `session.next.tool.progress`.
#[derive(Default)]
pub struct ToolProgressSites {
    inner: Mutex<BTreeMap<String, ToolProgressSite>>,
}

#[derive(Clone)]
pub struct ToolProgressSite {
    pub(crate) session_id: core_contracts::SessionId,
    pub(crate) message_id: String,
    pub(crate) cancellation: core_contracts::CancellationToken,
    pub(crate) scope: Option<core_runtime_services::event_scopes::EventScopeBinding>,
    pub(crate) context: PluginRunContext,
}

impl ToolProgressSites {
    pub(crate) fn insert(&self, call_id: String, site: ToolProgressSite) {
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(call_id, site);
    }

    pub(crate) fn remove(&self, call_id: &str) {
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(call_id);
    }

    pub(crate) fn get(&self, call_id: &str) -> Option<ToolProgressSite> {
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(call_id)
            .cloned()
    }
}

/// 复用已装配的阶段服务和扩展，每次创建句柄时重新绑定 Run。
#[derive(Clone)]
pub struct LoopEngine {
    pub(super) extensions: Vec<Arc<dyn LoopExtension>>,
    pub(super) limits: LoopLimits,
    /// Loop 所处 Cordis 宿主的运行上下文；创建句柄时按值复制，未注入时为 `None`。
    pub(super) plugin_ctx: Option<PluginRunContext>,
    /// 宿主签发的工具权限域；工具目录查询与调用按它的根作用域发起。
    /// 未注入时不访问 Tool Runtime，只保留内置工具。
    pub(super) tool_authority: Option<Arc<ToolAuthority>>,
    /// 正在执行的工具调用在模型回复里的位置，供进度监听器定位公开事件。
    pub(super) progress_sites: Arc<ToolProgressSites>,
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
            tool_authority: None,
            progress_sites: Arc::new(ToolProgressSites::default()),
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

    /// 共享本次插件代次的工具调用位置表，进度监听器从这里回查公开事件的位置。
    pub fn with_progress_sites(mut self, sites: Arc<ToolProgressSites>) -> Self {
        self.progress_sites = sites;
        self
    }

    /// 工具进度监听器按这里登记的调用位置发布公开事件。
    pub(crate) fn progress_sites(&self) -> Arc<ToolProgressSites> {
        Arc::clone(&self.progress_sites)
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
        // 执行只接管会话所有者已有的绑定，避免模型增量通过 SSE 反查目录或误发全局。
        let scope = match self.plugin_ctx.as_ref().and_then(|context| {
            context
                .get::<core_runtime_services::event_scopes::EventScopesService>()
                .ok()
        }) {
            Some(service) => Some(
                service
                    .call(|service, _| service.0.session(input.session_id.as_str()))
                    .map_err(|_| LoopCreateError {
                        reason: "event scopes unavailable".into(),
                    })?
                    .ok_or_else(|| LoopCreateError {
                        reason: "session event scope is not bound".into(),
                    })?,
            ),
            None => None,
        };
        Ok(DefaultLoopHandle::new(input, self.clone()).with_event_scope(scope))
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
                .then(|| ctx.current_turn.summary.turn_id.clone()),
                stage,
                payload: ctx.payload.clone(),
            };
            match plugin_ctx
                .waterfall::<LoopLifecycleWaterfall, _, _>(
                    args,
                    |args| async move { Ok(args.payload) },
                )
                .await
            {
                Ok(payload) => ctx.adopt_payload(payload),
                Err(error) => self.record_hook_error(ctx, stage, error.to_string()),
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
            ctx.stop.lock().unwrap().fail();
        }
    }

    /// 按固定顺序调度轮次：每轮结算后先检查停止条件，只有出错时才询问扩展是否重试。
    pub(super) async fn run_turns(&self, ctx: &mut LoopContext, handle: &DefaultLoopHandle) {
        if ctx.blocked() {
            return;
        }
        self.lifecycle_waterfall(ctx, LoopLifecycleStage::BeforeLoopStart)
            .await;
        self.take_stop_signal(ctx);
        self.emit_stage(ctx, LoopStage::LoopStart);
        self.append_user_input(ctx).await;
        loop {
            if !handle.try_open_turn(ctx) {
                break;
            }
            self.run_turn(ctx).await;
            // 先按重试记录判定，再结束上一次重试；之后如果决定重试，会重新登记。
            let check = self.check_turn_end(ctx);
            ctx.stop.lock().unwrap().turn_settled();
            let decision = match check {
                TurnCheck::Decided(decision) => decision,
                TurnCheck::Retry => self.decide_after_error(ctx).await,
            };
            // 以失败结束的运行统一在这里登记，无论失败来自哪一条判定。
            if decision == TurnDecision::Stop(LoopOutcome::Failed) {
                ctx.stop.lock().unwrap().fail();
            }
            ctx.current_turn = Default::default();
            match decision {
                TurnDecision::NextTurn => {}
                TurnDecision::Stop(_) => break,
            }
            tokio::task::yield_now().await;
        }
    }

    /// 本轮出错时询问扩展是否重试；没有扩展要求重试，或重试会超出预算时结束运行。
    ///
    /// 以失败结束的运行由轮次调度统一登记失败。
    pub(super) async fn decide_after_error(&self, ctx: &mut LoopContext) -> TurnDecision {
        // 用量未知时无法保证重试不超出预算，所以不再发出模型请求，也不询问扩展。
        if !ctx.usage_unknown && self.ask_for_retry(ctx).await.is_continue {
            return self.begin_retry(ctx);
        }
        TurnDecision::Stop(LoopOutcome::Failed)
    }

    /// 安排一次重试；重试会超出续推次数上限时改为按预算停止。
    fn begin_retry(&self, ctx: &mut LoopContext) -> TurnDecision {
        let Some(reason) = ctx.turn_error().map(|error| error.reason) else {
            return TurnDecision::NextTurn;
        };
        // 重试也要占用一个续推名额；额度已用完时按预算停止。
        if continuation_budget_exhausted(ctx) {
            ctx.stop(StopReason::MaxContinuations);
            return TurnDecision::Stop(LoopOutcome::Stopped);
        }
        ctx.stop.lock().unwrap().retrying(reason);
        TurnDecision::NextTurn
    }

    /// 调用续推 waterfall，返回扩展的决定；waterfall 自身出错时按不再重试处理。
    async fn ask_for_retry(&self, ctx: &mut LoopContext) -> Continuation {
        let Some(plugin_ctx) = self.plugin_ctx.as_ref() else {
            return Continuation::default();
        };
        let input = LoopContinuationInput {
            session_id: ctx.input.session_id.clone(),
            run_id: ctx.run_id().clone(),
            turn: ctx.current_turn().clone(),
            turn_count: ctx.turns().len(),
            tool_call_count: ctx.current_turn.tool_calls.len(),
            error: ctx.turn_error().cloned(),
        };
        let result = plugin_ctx
            .waterfall::<LoopContinuationWaterfall, _, _>(input, |_| async {
                Ok(Continuation::default())
            })
            .await;
        match result {
            Ok(decision) => {
                ctx.record_continuation(decision.clone());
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
            ctx.stop(StopReason::Requested(signal.source));
        }
    }

    /// 已开启的 Turn 始终发出 TurnEnd 并完成结算。
    async fn run_turn(&self, ctx: &mut LoopContext) {
        self.turn_start(ctx).await;
        self.run_context_assembly(ctx).await;
        self.run_llm_request(ctx).await;
        if ctx.turn_error().is_some() || ctx.current_turn.tool_calls.is_empty() {
            self.skip_tool_execution(ctx);
        } else {
            self.run_tool_execution(ctx).await;
        }
        self.turn_end(ctx).await;
        self.finalize(ctx).await;
    }

    async fn turn_start(&self, ctx: &mut LoopContext) {
        self.lifecycle_waterfall(ctx, LoopLifecycleStage::BeforeTurnStart)
            .await;
        self.take_stop_signal(ctx);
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
        ctx.current_turn.summary.finalize_complete = complete;
        ctx.check_final_budget();
        self.record_turn_outcome(ctx);
        ctx.remember_model_exchange();
        ctx.report.turns.push(ctx.current_turn.summary.clone());
        ctx.history.push(std::mem::take(&mut ctx.payload.turn));
        self.emit_stage(
            ctx,
            LoopStage::Finalized {
                finalize_complete: complete,
                succeeded: ctx.current_turn.summary.succeeded,
                stop_reason: ctx.current_turn.summary.stop_reason.clone(),
            },
        );
    }

    /// 按停止状态填写轮次记录；轮次记录只描述本轮发生的事。
    fn record_turn_outcome(&self, ctx: &mut LoopContext) {
        let state = ctx.stop.lock().unwrap();
        let interrupted = state.interrupted();
        let stop_reason = state.stop_reason().cloned();
        let succeeded =
            !interrupted && stop_reason.is_none() && ctx.current_turn.summary.errors.is_empty();
        ctx.current_turn.summary.succeeded = succeeded;
        // 被中断的轮次不写停止原因；中断是运行级的结果，不是某一种停止原因。
        ctx.current_turn.summary.stop_reason = if interrupted { None } else { stop_reason };
    }
}

/// 返回再开启一轮是否会超出续推次数上限。
fn continuation_budget_exhausted(ctx: &LoopContext) -> bool {
    let opening = ctx.turns().len() + 1;
    ctx.limits
        .max_continuations
        .is_some_and(|limit| opening > limit as usize + 1)
}
