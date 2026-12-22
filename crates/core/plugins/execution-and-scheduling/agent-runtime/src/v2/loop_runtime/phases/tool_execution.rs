use crate::v2::loop_runtime::{
    LoopContext, LoopEngine,
    model::reply_events::now_ms,
    recovery::approval,
    session::settlement::{SESSION_SERVICE_REQUIRED, append_tool_results, session_service},
    tools::batch::{BatchMode, PreparedSlot, ResultSlots, batch_mode},
};
use agent_runtime_contracts::execution_and_scheduling::{
    LoopErrorReason, ToolEvidence, ToolFailureKind, ToolResult,
};
use agent_runtime_contracts::services::execution_and_scheduling::events as ev;
use cordis_plugin_sdk::Event as _;
use model_access_contracts::inference::ContentBlock;
use std::{collections::HashSet, future::Future, pin::Pin, sync::Mutex};
use tool_execution_contracts::ToolPreparedCall;

impl LoopEngine {
    /// 执行本轮模型返回的工具调用，结果按调用顺序归集。
    ///
    /// 先准备第一个调用并按它的执行方式决定这一批如何执行；全部调用结束后，把每个
    /// 工具结果按调用顺序写入会话。写入失败记为工具阶段的错误：工具本身已经执行完，
    /// 但会话里缺少结果，所以本轮按失败结算。运行被中止后，写入超过结算时限的结果
    /// 各记一条同样的错误，阶段本身按完成处理，因为这一轮必然是被中断的。
    pub(in crate::v2::loop_runtime) async fn tool_execution(
        &self,
        ctx: &mut LoopContext,
    ) -> Result<(), (LoopErrorReason, String)> {
        if ctx.internal.approval.is_none() {
            ctx.internal.approval = self.stage_approval(ctx);
        }
        let results = BatchRunner {
            runtime: self,
            ctx,
            completed: Mutex::new(HashSet::new()),
        }
        .run_batch()
        .await;
        if !self.settle_approval(ctx) {
            return Ok(());
        }
        // 结果写回批次：每个调用按它在批次里的位置得到一个结果。
        let results: Vec<ToolResult> = results.into_iter().collect();
        debug_assert_eq!(results.len(), ctx.turn().tools.calls.len());
        for (index, result) in results.into_iter().enumerate() {
            ctx.turn_mut().tools.set_result(index, result);
        }
        debug_assert!(ctx.turn().tools.is_settled());
        // 工具调用计数按模型给出的调用数量累计，与执行方式和单个调用的结果无关。
        let count = u32::try_from(ctx.turn().tools.calls.len()).unwrap_or(u32::MAX);
        let turn = ctx.turn_mut();
        turn.summary.usage.tool_calls = count;
        turn.summary.tools_submitted = count;
        ctx.progress.record_tool_calls(count);

        // 会话服务是必需依赖：工具结果必须写入会话，下一轮的请求上下文才能读到。
        let Some(plugin_ctx) = self.plugin_ctx.as_ref() else {
            return Err((
                LoopErrorReason::HandlerFailed,
                SESSION_SERVICE_REQUIRED.to_owned(),
            ));
        };
        let sessions = session_service(plugin_ctx)?;
        let calls = ctx
            .turn()
            .tools
            .calls
            .iter()
            .map(|call| ContentBlock::ToolUse {
                id: call.id.clone(),
                name: call.name.clone(),
                input: call.arguments.clone(),
                caller: None,
                cache_control: None,
            })
            .collect::<Vec<_>>();
        let results = ctx
            .turn()
            .tools
            .results()
            .expect("every tool call writes a result");
        append_tool_results(
            ctx,
            &sessions,
            &calls,
            &results.into_iter().cloned().collect::<Vec<_>>(),
        )
        .await
        .map_err(|error| (LoopErrorReason::HandlerFailed, error))
    }

    /// 这次调用和它在模型回复里对应的内容块的位置；模型输出这次调用时记录。
    ///
    /// 模型的回复没有成功结束的轮次里没有记录内容块，调用事件没有可定位的位置，不发布。
    fn tool_call_site<'a>(
        &self,
        ctx: &'a LoopContext,
        index: usize,
    ) -> Option<(ToolCallRef<'a>, ev::BlockLocation)> {
        let call = tool_call_at(ctx, index)?;
        let block = ctx.turn().tools.calls[index].location.clone()?;
        Some((call, block))
    }

    /// 一个工具调用即将交给工具运行时：发布开始事件，载荷带模型给出的调用和内容块的位置。
    fn notify_tool_started(&self, ctx: &LoopContext, index: usize) {
        let Some(plugin_ctx) = self.plugin_ctx.as_ref() else {
            return;
        };
        let Some((call, block)) = self.tool_call_site(ctx, index) else {
            return;
        };
        let emitted = plugin_ctx.emit::<ev::ToolCallStartedEvent>(
            ev::EventEnvelope::now(
                ev::ToolCallStartedEvent::NAME,
                ev::ToolCallStarted {
                    session_id: ctx.input.session_id.clone(),
                    run_id: ctx.input.run_id.clone(),
                    turn_id: ctx.turn().summary.turn_id.clone(),
                    call_id: call.id.to_owned(),
                    tool: call.name.to_owned(),
                    input: call.input.clone(),
                    block: block.clone(),
                },
            )
            .with_source(ev::SOURCE)
            .with_session_id(ctx.input.session_id.to_string())
            .with_visibility(ev::ToolCallStartedEvent::VISIBILITY),
        );
        Self::report_emit_failure("loop.tool_call_started", emitted);
    }

    /// 一个工具调用有了结果：发布结束事件，载荷带结果和结束时间。
    ///
    /// `effective` 是工具运行时报告的实际生效的调用参数；没有时用模型给出的参数。
    fn notify_tool_completed(
        &self,
        ctx: &LoopContext,
        index: usize,
        effective: Option<&serde_json::Value>,
        result: &ToolResult,
    ) {
        let Some(plugin_ctx) = self.plugin_ctx.as_ref() else {
            return;
        };
        let Some((call, block)) = self.tool_call_site(ctx, index) else {
            return;
        };
        agent_telemetry::event!(
            Debug,
            "tool_result_input_source",
            call_id = call.id,
            effective_input = effective.is_some(),
        );
        let input = effective.unwrap_or(call.input);
        let payload = ev::ToolCallCompleted {
            session_id: ctx.input.session_id.clone(),
            run_id: ctx.input.run_id.clone(),
            turn_id: ctx.turn().summary.turn_id.clone(),
            call_id: call.id.to_owned(),
            tool: call.name.to_owned(),
            input: input.clone(),
            block,
            result: result.clone(),
            ended_at_ms: now_ms(),
        };
        // 工具完成事件由总线在接收侧监听同一事件并落盘，发布方不等待持久化结果。
        let event = ev::EventEnvelope::now(ev::ToolCallCompletedEvent::NAME, payload)
            .with_source(ev::SOURCE)
            .with_session_id(ctx.input.session_id.to_string())
            .with_visibility(ev::ToolCallCompletedEvent::VISIBILITY);
        let emitted = plugin_ctx.emit::<ev::ToolCallCompletedEvent>(event);
        Self::report_emit_failure("loop.tool_call_completed", emitted);
    }
}

/// 编排一批工具调用的执行：准备、判定如何执行、执行、归并结果。
///
/// 它只通过 [`BatchRuntime`] 访问工具运行时，所以同一个编排既可以配合真实的工具运行时
/// 服务，也可以配合单元测试提供的替身。
struct BatchRunner<'a, R> {
    /// 本轮的执行上下文：取消令牌和模型返回的工具调用都从这里读取。
    ctx: &'a LoopContext,
    /// 准备和执行工具调用的地方。
    runtime: &'a R,
    /// 已经发布过结束事件的调用下标。同时执行的调用在各自返回时发布结束事件，
    /// 结果归入槽位时不再发布，保证每个调用只发布一次。
    completed: Mutex<HashSet<usize>>,
}

impl<R: BatchRuntime> BatchRunner<'_, R> {
    /// 执行本轮的全部工具调用，按调用顺序返回每个调用的结果。
    ///
    /// 先准备第一个调用并读取它的执行方式：必须独占执行时整批逐个执行，后面的调用
    /// 轮到时再准备。否则把其余调用也准备出来再判定一次，这样后面出现的独占调用
    /// 也能让整批改为逐个执行。
    async fn run_batch(&self) -> Vec<ToolResult> {
        let calls = tool_calls(self.ctx);
        let mut slots = ResultSlots::new(calls.len());
        let Some((first, rest)) = calls.split_first() else {
            return Vec::new();
        };
        let Preparation::Ready(first) = self.prepare_slot(&mut slots, 0, first).await else {
            return collected(slots);
        };
        if first.requires_sequential() {
            self.run_sequential(&mut slots, first, rest).await;
            return collected(slots);
        }
        // 第一个调用可以与其他调用同时执行，或者已经有结果：把其余调用也准备出来，
        // 这样后面出现的独占调用也能让整批改为逐个执行。
        let mut batch = vec![first];
        // 准备后面的调用时服务调用本身出错：出错的调用及其后面的调用已经记为不可用，
        // 不再准备它们。出错之前已经准备好的调用照常执行，所以这里照常往下走。
        self.prepare_rest(&mut slots, rest, &mut batch).await;
        match batch_mode(&batch) {
            // 这一批里已经准备好的调用按调用顺序逐个执行；没有需要再准备的调用。
            BatchMode::Sequential => self.run_prepared_in_order(&mut slots, 0, &batch).await,
            BatchMode::Parallel => self.run_parallel(&mut slots, batch).await,
        }
        collected(slots)
    }

    /// 按调用顺序准备第一个调用之外的全部调用，把准备结果追加到 `batch`。
    ///
    /// 服务调用本身出错时，从出错的那一个调用起剩余的调用都记为不可用，不再准备后面的
    /// 调用，已经追加到 `batch` 的准备结果保持不变。
    async fn prepare_rest(
        &self,
        slots: &mut ResultSlots<ToolResult>,
        rest: &[ToolCallRef<'_>],
        batch: &mut Vec<PreparedSlot<ToolPreparedCall>>,
    ) {
        for (offset, call) in rest.iter().enumerate() {
            let index = offset + 1;
            match self.prepare_slot(slots, index, call).await {
                Preparation::Ready(slot) => batch.push(slot),
                Preparation::Unavailable => return,
            }
        }
    }

    /// 准备一个调用。调用如果已经有结果，把结果写进它的槽位。
    ///
    /// 服务调用本身出错时，这个调用和它后面的调用都无法再取得结果：从这个调用的槽位
    /// 起都记为不可用，并返回 [`Preparation::Unavailable`]，调用方不再准备后面的调用。
    async fn prepare_slot(
        &self,
        slots: &mut ResultSlots<ToolResult>,
        index: usize,
        call: &ToolCallRef<'_>,
    ) -> Preparation {
        let slot = agent_telemetry::Scope::current()
            .tool(call.id)
            .during(self.runtime.prepare(self.ctx, call))
            .await;
        let Some(slot) = slot else {
            self.fill_from(slots, index, unavailable_result());
            return Preparation::Unavailable;
        };
        if let PreparedSlot::Settled(result) = &slot {
            self.record(slots, index, result.clone(), None);
        }
        Preparation::Ready(slot)
    }

    /// 把一个调用的结果写进它的槽位，并发布这次调用的终态。
    ///
    /// 每个调用得到结果都经过这里：准备时就已经确定的、执行出来的、运行取消后不再
    /// 执行的、运行时不可用的。终态紧跟结果发布，客户端才不会把一次已经结束的调用
    /// 一直显示为运行中，或者在运行结束时显示为已取消。
    fn record(
        &self,
        slots: &mut ResultSlots<ToolResult>,
        index: usize,
        result: ToolResult,
        effective: Option<serde_json::Value>,
    ) {
        self.notify_completed(index, &result, effective.as_ref());
        slots.put(index, result);
    }

    /// 发布一次调用的结束事件；同一个调用只发布一次。
    fn notify_completed(
        &self,
        index: usize,
        result: &ToolResult,
        effective: Option<&serde_json::Value>,
    ) {
        if self.completed.lock().unwrap().insert(index) {
            self.runtime.completed(self.ctx, index, result, effective);
        }
    }

    /// 把从 `from` 起的每个调用记为同一个结果：这些调用不再准备或执行，各有一个结果。
    fn fill_from(&self, slots: &mut ResultSlots<ToolResult>, from: usize, result: ToolResult) {
        for index in from..slots.len() {
            self.record(slots, index, result.clone(), None);
        }
    }

    /// 逐个执行本轮的调用：轮到每个调用时才准备它，准备后立即执行。
    ///
    /// `leading` 是已经准备好的第一个调用，直接执行，不再准备；`rest` 是还没有准备的
    /// 调用，按顺序逐个准备并执行。准备下一个调用之前检查取消令牌：运行已取消时，
    /// 后面的调用不再准备和执行，各记为已取消。
    async fn run_sequential(
        &self,
        slots: &mut ResultSlots<ToolResult>,
        leading: PreparedSlot<ToolPreparedCall>,
        rest: &[ToolCallRef<'_>],
    ) {
        self.run_prepared_in_order(slots, 0, &[leading]).await;
        for (offset, call) in rest.iter().enumerate() {
            let index = offset + 1;
            // 还没有准备的调用在运行取消后不再准备，直接记为已取消。
            if self.ctx.is_cancelled() {
                self.fill_from(slots, index, ToolResult::Cancelled);
                return;
            }
            let Preparation::Ready(slot) = self.prepare_slot(slots, index, call).await else {
                return;
            };
            self.run_prepared_in_order(slots, index, &[slot]).await;
        }
    }

    /// 按顺序执行一批已经准备好的调用，一个返回之后才开始下一个。
    ///
    /// `first_index` 是这批调用里第一个调用的下标。已经准备好的调用逐个经
    /// [`Self::run_one`] 执行：运行被取消后，还没有开始的调用不再调用工具运行时，
    /// 正在执行的调用不再等待，记为结果未知；尚未开始的调用仍记为已取消。
    async fn run_prepared_in_order(
        &self,
        slots: &mut ResultSlots<ToolResult>,
        first_index: usize,
        prepared: &[PreparedSlot<ToolPreparedCall>],
    ) {
        for (offset, slot) in prepared.iter().enumerate() {
            self.run_one(slots, first_index + offset, slot).await;
        }
    }

    /// 执行一个准备结果，把结果写进下标为 `index` 的槽位。
    ///
    /// 已有结果的调用在准备时就已经写入了结果，这里什么也不做。待执行的调用经
    /// [`Self::invoke_or_cancel`] 执行：运行被取消时不再等待它，结果记为已取消。
    async fn run_one(
        &self,
        slots: &mut ResultSlots<ToolResult>,
        index: usize,
        slot: &PreparedSlot<ToolPreparedCall>,
    ) {
        let PreparedSlot::Runnable { call, .. } = slot else {
            return;
        };
        // 运行已经取消时不再调用工具运行时，这个调用没有开始，也就没有开始事件。
        let started = !self.ctx.is_cancelled();
        if started {
            if !self.runtime.authorize_start(self.ctx, index) {
                self.record(slots, index, unavailable_result(), None);
                return;
            }
            self.runtime.started(self.ctx, index);
        }
        let (result, effective) = self.invoke_or_cancel(call.clone()).await;
        if started {
            self.runtime.reconcile(self.ctx, index, &result);
        }
        self.record(slots, index, result, effective);
    }

    /// 执行一个调用，返回它的结果；本次运行被取消时不再等待它。
    ///
    /// 进入之前令牌已经取消时，不调用工具运行时，这个调用按“没有开始”记为已取消。
    /// 执行期间令牌取消时，释放工具调用的 future 并记为结果未知：工具体之后的收尾由
    /// 工具运行时和工具自己负责，循环不等它。两个分支同时就绪时保留工具的真实结果，
    /// 所以先轮询工具调用，再等待取消。
    ///
    /// 只有用户中止会取消令牌。扩展要求停止或预算用尽只登记停止原因，这里的等待
    /// 不受影响，工具仍然运行到结束。
    async fn invoke_or_cancel(
        &self,
        call: ToolPreparedCall,
    ) -> (ToolResult, Option<serde_json::Value>) {
        if self.ctx.is_cancelled() {
            return (ToolResult::Cancelled, None);
        }
        let mut invoke = self.runtime.invoke(call);
        tokio::select! {
            biased;
            result = &mut invoke => result,
            () = self.ctx.cancelled() => (ToolResult::OutcomeUnknown, None),
        }
    }

    /// 同时执行一批已经准备好的调用，等它们全部返回。
    ///
    /// 待执行的调用一起放行；已有结果的调用不需要执行。每个调用的结果带着它在批次里的
    /// 位置返回，全部返回之后才写进各自的槽位，等待期间不持有任何锁。运行被取消时
    /// 每个还在执行的调用都按 [`Self::invoke_or_cancel`] 记为结果未知，整批随即返回。
    async fn run_parallel(
        &self,
        slots: &mut ResultSlots<ToolResult>,
        batch: Vec<PreparedSlot<ToolPreparedCall>>,
    ) {
        let running: Vec<(usize, ToolPreparedCall)> = batch
            .into_iter()
            .enumerate()
            .filter_map(|(index, slot)| match slot {
                PreparedSlot::Runnable { call, .. } => Some((index, call)),
                PreparedSlot::Settled(_) => None,
            })
            .collect();
        let executed: Vec<(usize, ToolResult, Option<serde_json::Value>)> =
            futures_util::future::join_all(running.into_iter().map(|(index, call)| async move {
                // 运行已经取消时不再调用工具运行时，这个调用没有开始，也就没有开始事件。
                let started = !self.ctx.is_cancelled();
                if started {
                    if !self.runtime.authorize_start(self.ctx, index) {
                        return (index, unavailable_result(), None);
                    }
                    self.runtime.started(self.ctx, index);
                }
                let (result, effective) = self.invoke_or_cancel(call).await;
                if started {
                    self.runtime.reconcile(self.ctx, index, &result);
                }
                // 同时执行的调用互不等待：结果一返回就发布结束事件。
                self.notify_completed(index, &result, effective.as_ref());
                (index, result, effective)
            }))
            .await;
        for (index, result, effective) in executed {
            self.record(slots, index, result, effective);
        }
    }
}

/// 一个工具调用在模型回复里的三个字段；准备和执行按借用读取它们。
struct ToolCallRef<'a> {
    /// 模型给出的调用标识。
    id: &'a str,
    /// 被调用的工具名。
    name: &'a str,
    /// 模型给出的调用参数。
    input: &'a serde_json::Value,
    /// 调用所在内容块的消息标识；回复没有正常结束时为空。
    message_id: Option<&'a str>,
}

/// 准备一个调用的结局。
enum Preparation {
    /// 准备成功。调用如果已经有结果，它的结果已经写进了槽位。
    Ready(PreparedSlot<ToolPreparedCall>),
    /// 服务调用本身出错：宿主上下文已失效，或者工具运行时服务已被撤下。从这个调用起
    /// 的槽位都已经记为不可用，本轮后面的调用不再准备。
    Unavailable,
}

/// 编排一批工具调用时，对工具运行时的全部需要：准备一个调用，执行一个已经准备好的
/// 调用。
///
/// 编排只通过这个 trait 访问工具运行时。生产环境里由 [`LoopEngine`] 实现，走真实的
/// 工具运行时服务；单元测试提供自己的实现，用来构造真实服务无法构造的情形，例如
/// 准备到一半时服务调用本身出错。
trait BatchRuntime {
    /// 准备一次模型发起的工具调用。
    ///
    /// 返回待执行的调用，或者一个已经确定的结果；服务调用本身出错时返回 `None`。
    fn prepare<'a>(
        &'a self,
        ctx: &'a LoopContext,
        call: &'a ToolCallRef<'a>,
    ) -> Pin<Box<dyn Future<Output = Option<PreparedSlot<ToolPreparedCall>>> + Send + 'a>>;

    /// 执行一个已经准备好的调用，返回它的结果。
    fn invoke<'a>(
        &'a self,
        call: ToolPreparedCall,
    ) -> Pin<Box<dyn Future<Output = (ToolResult, Option<serde_json::Value>)> + Send + 'a>>;

    /// 一个调用即将执行。默认什么都不做；真实的工具运行时在这里发布开始事件。
    fn started(&self, _ctx: &LoopContext, _index: usize) {}
    /// 向恢复流程报告该工具调用的执行结果。
    fn reconcile(&self, _ctx: &LoopContext, _index: usize, _result: &ToolResult) {}
    /// 在工具实际启动前检查是否可以执行。
    fn authorize_start(&self, _ctx: &LoopContext, _index: usize) -> bool {
        true
    }

    /// 一个调用得到了结果。默认什么都不做；真实的工具运行时在这里发布结束事件。
    /// 同时执行的调用在各自返回时调用，所以每个调用的结束事件紧跟它自己的结果。
    fn completed(
        &self,
        _ctx: &LoopContext,
        _index: usize,
        _result: &ToolResult,
        _effective: Option<&serde_json::Value>,
    ) {
    }
}

impl BatchRuntime for LoopEngine {
    /// 校验调用并准备本批次的一个工具。
    fn prepare<'a>(
        &'a self,
        ctx: &'a LoopContext,
        call: &'a ToolCallRef<'a>,
    ) -> Pin<Box<dyn Future<Output = Option<PreparedSlot<ToolPreparedCall>>> + Send + 'a>> {
        Box::pin(self.prepare_tool(ctx, call.id, call.name, call.input, call.message_id))
    }

    /// 执行已经准备好的工具调用。
    fn invoke<'a>(
        &'a self,
        call: ToolPreparedCall,
    ) -> Pin<Box<dyn Future<Output = (ToolResult, Option<serde_json::Value>)> + Send + 'a>> {
        Box::pin(self.invoke_tool(call))
    }

    /// 向恢复流程报告该工具调用的执行结果。
    fn reconcile(&self, ctx: &LoopContext, index: usize, result: &ToolResult) {
        if let (Some(plugin), Some(call)) = (self.plugin_ctx.as_ref(), tool_call_at(ctx, index)) {
            let evidence = if approval::cancelled_before_grant(ctx) {
                ToolEvidence::NotExecuted
            } else if approval::skip_completion(ctx) {
                return;
            } else {
                tool_evidence(result)
            };
            let _ = crate::v2::runtime::recovery::tool(plugin, &ctx.input, call.id, evidence);
        }
    }
    /// 在工具实际启动前检查是否可以执行。
    fn authorize_start(&self, ctx: &LoopContext, index: usize) -> bool {
        let Some(plugin) = self.plugin_ctx.as_ref() else {
            return true;
        };
        let Some(call) = tool_call_at(ctx, index) else {
            return false;
        };
        crate::v2::runtime::recovery::tool(
            plugin,
            &ctx.input,
            call.id,
            agent_runtime_contracts::execution_and_scheduling::ToolEvidence::Started,
        )
        .is_ok()
    }
    /// 发布单项工具调用的开始事件。
    fn started(&self, ctx: &LoopContext, index: usize) {
        self.notify_tool_started(ctx, index);
    }

    /// 发布单项工具调用的结束事件。
    fn completed(
        &self,
        ctx: &LoopContext,
        index: usize,
        result: &ToolResult,
        effective: Option<&serde_json::Value>,
    ) {
        if !approval::skip_completion(ctx) {
            self.notify_tool_completed(ctx, index, effective, result);
        }
    }
}

/// 将工具结果转换成恢复流程使用的执行证据。
fn tool_evidence(result: &ToolResult) -> ToolEvidence {
    match result {
        ToolResult::Skipped
        | ToolResult::Rejected { .. }
        | ToolResult::Failed {
            kind: ToolFailureKind::Rejected,
            ..
        } => ToolEvidence::NotExecuted,
        ToolResult::Completed(_)
        | ToolResult::Failed {
            kind: ToolFailureKind::Execution,
            ..
        } => ToolEvidence::Completed,
        // Timeouts, unavailable runtimes and future unrecognized failure
        // kinds cannot establish whether an invocation took effect.
        ToolResult::OutcomeUnknown | ToolResult::Cancelled | ToolResult::Failed { .. } => {
            ToolEvidence::Unknown
        }
    }
}

/// 取出本轮里下标为 `index` 的工具调用；下标超出本轮的调用数量时返回 `None`。
fn tool_call_at(ctx: &LoopContext, index: usize) -> Option<ToolCallRef<'_>> {
    let call = ctx.turn().tools.calls.get(index)?;
    Some(ToolCallRef {
        id: &call.id,
        name: &call.name,
        input: &call.arguments,
        message_id: call
            .location
            .as_ref()
            .map(|block| block.message_id.as_str()),
    })
}

/// 按调用顺序取出本轮的工具调用。
fn tool_calls(ctx: &LoopContext) -> Vec<ToolCallRef<'_>> {
    ctx.turn()
        .tools
        .calls
        .iter()
        .map(|call| ToolCallRef {
            id: &call.id,
            name: &call.name,
            input: &call.arguments,
            message_id: call
                .location
                .as_ref()
                .map(|block| block.message_id.as_str()),
        })
        .collect()
}
/// 服务调用出错时一个调用的结果；宿主上下文已失效或服务已撤下，这个调用没有办法再
/// 取得结果。
fn unavailable_result() -> ToolResult {
    ToolResult::Failed {
        kind: ToolFailureKind::Unavailable,
        detail: "tool runtime is unavailable".into(),
    }
}

/// 按调用顺序取出全部结果。
///
/// 到这里时每个槽位都必须有结果：准备、执行、取消和运行时不可用这几种经过，各自都会为
/// 每个调用写入一个结果。如果还有槽位是空的，说明实现有缺陷；这时不能悄悄用空列表
/// 代替，否则会话和下一次模型请求里不会有任何工具结果，而调用计数仍按调用数量记账。
fn collected(slots: ResultSlots<ToolResult>) -> Vec<ToolResult> {
    slots.collect_in_call_order().unwrap_or_else(|| {
        unreachable!("every tool call writes a result, so no slot can be left empty")
    })
}

#[cfg(test)]
#[path = "../../../../tests/unit/v2/loop_runtime/tool_execution_invoke.rs"]
mod tests;
