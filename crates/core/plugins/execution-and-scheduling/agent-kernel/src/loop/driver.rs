//! 每 Run 唯一的 LoopDriver：按 loop_and_state.md 3.1 主 Loop 串行推进。
//!
//! 驱动持有自己的 RunLease（fence）；接管后旧驱动的写入被 RunStore 以
//! StaleRun 拒绝，旧驱动随即退出，不与新代竞争。所有历史写入都经 RunStore
//! 原子提交；执行闭包不直接写历史。

use std::collections::HashMap;
use std::sync::Arc;

use agent_runtime_contracts::agent_kernel::{
    AssembleRequest, AssembledContext, AuditSamplingDecision, BeforeSendObserver,
    BeforeSendRequest, DurableEvent, ExecuteToolCall, ModelCapabilityQuery, ModelChunk,
    ModelDispatchKind, ModelFinish, ModelReply, ObservationAccepted, PolicyDecision,
    PolicyDecisionRequest, PrepareModelCall, PrepareToolCall, PreparedToolCall,
    ReceiptQueryResult, RequestAuditRecord, ResolveApproval, RunLease,
    RuntimeDelta, RuntimeSignal, ToolCatalogQuery, ToolExecutionReport, ToolReceiptQuery,
};
use agent_runtime_contracts::execution_and_scheduling::{
    LoopOutcome, LoopPayload, Phase, PhaseRecord, PhaseResult, StopReason,
    ToolResult as LegacyToolResult, ToolResultData as LegacyToolResultData, TurnSummary,
    UsageSummary,
};
use agent_runtime_contracts::services::execution_and_scheduling::{
    LoopContinuationInput, LoopLifecycleHook, LoopLifecycleStage, LoopPhaseHook, LoopStage,
};
use chrono::{SecondsFormat, Utc};
use core_contracts::agent_kernel::{
    ApprovalResolution, AttemptId, BarrierReceipt, BarrierRequest, CallId, CancellationData,
    CommitFacts, CommitReceipt, CommitSeq, DenialData, DenialReason, Digest, DurableFact,
    ExecutionGrant, ExecutionPermit, FactEnvelope, FactId, KernelError, KernelErrorCode, LocalOutcomeEvidence,
    NewFact, OperationId, PublicationGap, PublicationGapReason, Revision, RunId, RunTerminal,
    Timestamp, ToolFailureData, ToolOutcome, UnknownOutcomeData,
};
use core_contracts::{CancellationToken, TurnId};
use futures_util::StreamExt;
use futures_util::future::{BoxFuture, join_all};

use super::kernel::{AgentKernel, run_id_for};
use super::view::{CallView, RunView, read_view};
use crate::digest::{self, CANDIDATE_SCHEMA_VERSION, FACT_PAYLOAD_DOMAIN};
use crate::publish::{FactProjector, ProjectionOutcome};

/// 提交请求摘要域（排除 fence 与 expected_revision）。
const COMMIT_DOMAIN: &str = "agent_kernel.commit_request.v1";
/// 门请求摘要域。
const GATE_DOMAIN: &str = "agent_kernel.gate_request.v1";
/// 模型绑定摘要域。
const MODEL_BINDING_DOMAIN: &str = "agent_kernel.model_binding.v1";
/// 公开事件投影摘要域。
const PUBLIC_EVENT_DOMAIN: &str = "agent_kernel.public_event.v1";
/// 存储请求 DTO（CommitFacts/OpenExecutionGate）自带的 schema_version；
/// 请求摘要信封使用同一值（候选 1，待契约冻结）。
const REQUEST_SCHEMA_VERSION: u32 = 1;
/// 写冲突重试上限（有界）。
const MAX_WRITE_RETRIES: u32 = 64;

/// 当前 UTC 时间戳（候选 RFC 3339 毫秒约定）。
fn now_timestamp() -> Timestamp {
    Timestamp(Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true))
}

fn legacy_tool_result(outcome: &ToolOutcome) -> LegacyToolResult {
    match outcome {
        ToolOutcome::Succeeded(data) => LegacyToolResult::Completed(LegacyToolResultData {
            content: data
                .content
                .as_str()
                .map(str::to_owned)
                .unwrap_or_else(|| data.content.to_string()),
            structured: Some(data.content.clone()),
            truncated: false,
            is_error: false,
        }),
        ToolOutcome::Failed(data) => LegacyToolResult::Failed {
            kind: agent_runtime_contracts::execution_and_scheduling::ToolFailureKind::Execution,
            detail: data.message.clone(),
        },
        ToolOutcome::Denied(data) => LegacyToolResult::Rejected {
            reason: data.message.clone(),
            code: Some(format!("{:?}", data.reason)),
        },
        ToolOutcome::Cancelled(_) => LegacyToolResult::Cancelled,
        ToolOutcome::OutcomeUnknown(_) => LegacyToolResult::OutcomeUnknown,
    }
}

/// 一次模型步骤的结果。
enum ModelOutcome {
    /// 完整回复已提交且无工具调用。
    NoTools,
    /// 完整回复已提交，携带工具意图（意图已持久化于回复事实）。
    Tools,
    /// 取消收尾（门前）。
    Cancelled,
    /// 明确失败（含正文曝光后不自动完整重发）。
    Failed,
}

/// 工具批次结算结果。
enum BatchOutcome {
    /// 全部 call 闭合，可回到装配。
    Closed,
    /// WaitingExternal：等待外部审批，驱动停泊。
    Parked,
    /// 回执 Pending：执行仍在途，保持等待，不持久化 Unknown。
    Pending,
    /// OutcomeUnknown：本 Run 不自动进入下一模型，停在对账态。
    Reconciling,
}

/// 审批分流结果。
enum ApprovalFlow {
    /// 仍 Pending，保持 WaitingExternal。
    Parked,
    /// 批准并形成一次性 grant。
    Grant(Box<ExecutionGrant>),
    /// 终态结果（Denied/Cancelled）。
    Outcome(ToolOutcome),
}

/// 内核内部 before_send 观测器：请求审计＋摘要受理。
struct KernelObserver {
    events: Arc<dyn agent_runtime_contracts::agent_kernel::EventSink>,
    turn_id: TurnId,
    run_id: RunId,
}

impl BeforeSendObserver for KernelObserver {
    fn before_send<'a>(
        &'a self,
        request: BeforeSendRequest,
    ) -> BoxFuture<'a, Result<ObservationAccepted, KernelError>> {
        Box::pin(async move {
            let record = RequestAuditRecord {
                schema_version: 1,
                audit_id: format!("audit-{}", request.descriptor.attempt_id.as_str()),
                turn_id: self.turn_id.clone(),
                run_id: self.run_id.clone(),
                attempt_id: request.descriptor.attempt_id.clone(),
                model_request_id: request.descriptor.model_request_id.clone(),
                request_digest: request.request_digest.clone(),
                binding_digest: request.descriptor.binding_digest.clone(),
                dispatch_kind: ModelDispatchKind::Stream,
                occurred_at: now_timestamp(),
                sampling: AuditSamplingDecision::Disabled,
                redaction_version: "v1".to_string(),
                retention_class: "audit".to_string(),
                body_sample: None,
            };
            self.events.audit_before_send(record).await?;
            Ok(ObservationAccepted {
                model_request_id: request.descriptor.model_request_id,
                attempt_id: request.descriptor.attempt_id,
                request_digest: request.request_digest,
            })
        })
    }
}

/// 每 Run 唯一的串行推进者。
pub(crate) struct LoopDriver {
    kernel: Arc<AgentKernel>,
    lease: RunLease,
    input: String,
    cancel: CancellationToken,
    seq: u64,
    binding_digest: Digest,
    payload: LoopPayload,
    phase_records: Vec<PhaseRecord>,
    pending_stop: Option<StopReason>,
    /// waterfall 监听器返回错误：按 v2 只记录对应阶段错误并以 Failed 结算，
    /// 不当成外部取消（Interrupted），也不当成扩展要求的停止（Stopped）。
    hook_failed: bool,
    lifecycle_started: bool,
}

impl LoopDriver {
    pub(crate) fn new(
        kernel: Arc<AgentKernel>,
        lease: RunLease,
        input: String,
        cancel: CancellationToken,
    ) -> Result<Self, KernelError> {
        let binding_digest = digest::run_binding_digest(&lease.binding)?;
        Ok(Self {
            kernel,
            lease,
            input,
            cancel,
            seq: 0,
            binding_digest,
            payload: LoopPayload::default(),
            phase_records: Vec::new(),
            pending_stop: None,
            hook_failed: false,
            lifecycle_started: false,
        })
    }

    fn turn_id(&self) -> TurnId {
        self.lease.handle.turn_id.clone()
    }

    fn run_id(&self) -> RunId {
        self.lease.handle.run_id.clone()
    }

    /// 顶层推进：错误时尽力收敛到唯一 Failed 终态（StaleRun/已终态除外）。
    pub(crate) async fn run(mut self) {
        let run_id = self.run_id();
        if let Err(error) = self.drive().await {
            match error.code {
                KernelErrorCode::StaleRun | KernelErrorCode::RunTerminated => {}
                _ => {
                    let _ = self.finalize(RunTerminal::Failed).await;
                }
            }
        }
        self.kernel.mark_inactive(&run_id);
    }

    fn host_context(&self) -> Option<super::LoopHostContext> {
        self.kernel.host_context.clone().or_else(|| {
            self.kernel
                .host_contexts
                .as_ref()?
                .context_for(&self.turn_id(), &self.run_id())
        })
    }

    fn projected_payload(&self, view: &RunView) -> LoopPayload {
        let mut payload = self.payload.clone();
        if let Some(context) = self.host_context() {
            payload.agent_context = context.agent_context;
        }
        payload.turn = Default::default();
        if let Some(reply) = &view.latest_reply
            && let DurableFact::ModelResponseCommitted {
                content,
                tool_calls,
                ..
            } = &reply.fact
        {
            payload.turn.model_response = content
                .iter()
                .filter_map(|block| match block {
                    core_contracts::agent_kernel::ModelBlock::Text(text) => Some(text.as_str()),
                    _ => None,
                })
                .collect::<Vec<_>>()
                .join("");
            payload.turn.tool_calls = tool_calls
                .iter()
                .map(|call| call.tool_name.clone())
                .collect();
        }
        payload.turn.tool_results = view
            .all_call_outcomes
            .iter()
            .map(|(_, outcome)| legacy_tool_result(outcome))
            .collect();
        payload
    }

    fn projected_summary(&self, view: &RunView, succeeded: bool) -> TurnSummary {
        let mut usage = UsageSummary::default();
        let mut model_submitted = false;
        for envelope in &view.facts {
            if let DurableFact::ModelResponseCommitted { usage: reply, .. } = &envelope.fact {
                usage.model_requests = usage.model_requests.saturating_add(1);
                usage.prompt_tokens = usage.prompt_tokens.saturating_add(reply.input_tokens);
                usage.completion_tokens =
                    usage.completion_tokens.saturating_add(reply.output_tokens);
                model_submitted = true;
            }
        }
        usage.tool_calls = view.all_call_outcomes.len() as u32;
        TurnSummary {
            turn_id: self.turn_id(),
            succeeded,
            model_submitted,
            tools_submitted: usage.tool_calls,
            finalize_complete: view.terminal.is_some(),
            phases: self.phase_records.clone(),
            usage,
            stop_reason: self.pending_stop.clone(),
            ..Default::default()
        }
    }

    fn adopt_decision(&mut self, decision: super::LoopHookDecision) {
        if let Some(prompt) = decision.payload.prompt.clone() {
            self.input = prompt.text;
        }
        self.payload = decision.payload;
        self.payload.prompt = None;
        if let Some(stop) = decision.stop.or(self
            .payload
            .stop_signal
            .take()
            .map(|signal| signal.stop_reason))
        {
            self.pending_stop = Some(stop);
            self.cancel.cancel();
        }
    }

    async fn lifecycle_hook(
        &mut self,
        stage: LoopLifecycleStage,
        view: &RunView,
    ) -> Result<(), KernelError> {
        let Some(context) = self.host_context() else {
            return Ok(());
        };
        let payload = self.projected_payload(view);
        let hook = LoopLifecycleHook {
            session_id: context.session_id,
            run_id: agent_runtime_contracts::execution_and_scheduling::RunId::new(
                context.run_id.as_str().to_owned(),
            ),
            turn_id: matches!(
                stage,
                LoopLifecycleStage::BeforeTurnStart | LoopLifecycleStage::AfterTurnEnd
            )
            .then(|| self.turn_id()),
            stage,
            payload: payload.clone(),
            run_usage: self.projected_summary(view, view.terminal.is_none()).usage,
            turn_usage: (stage == LoopLifecycleStage::AfterTurnEnd)
                .then(|| self.projected_summary(view, true).usage),
        };
        match self.kernel.hooks.lifecycle(hook).await {
            Ok(decision) => self.adopt_decision(decision),
            Err(_message) => {
                // 与 v2 一致：BeforeLoopStart/BeforeTurnStart/AfterTurnEnd 出错只记录对应
                // 阶段错误并让本轮以 Failed 结算；BeforeLoopEnd 出错时运行结果已定，不改写。
                if matches!(
                    stage,
                    LoopLifecycleStage::BeforeLoopStart
                        | LoopLifecycleStage::BeforeTurnStart
                        | LoopLifecycleStage::AfterTurnEnd
                ) {
                    self.hook_failed = true;
                    self.cancel.cancel();
                }
            }
        }
        Ok(())
    }

    async fn phase_hook(
        &mut self,
        phase: Phase,
        result: Option<PhaseResult>,
        view: &RunView,
    ) -> Result<(), KernelError> {
        let Some(context) = self.host_context() else {
            return Ok(());
        };
        let payload = self.projected_payload(view);
        let tool_call_count = payload.turn.tool_calls.len();
        // v2：未执行的阶段不进入 Phase waterfall 协议（skip_tool_execution 只记录＋发事件）。
        if result != Some(PhaseResult::NotExecuted) {
            let decision = self
                .kernel
                .hooks
                .phase(LoopPhaseHook {
                    session_id: context.session_id,
                    run_id: agent_runtime_contracts::execution_and_scheduling::RunId::new(
                        context.run_id.as_str().to_owned(),
                    ),
                    turn_id: self.turn_id(),
                    phase,
                    result,
                    payload,
                })
                .await;
            match decision {
                Ok(decision) => self.adopt_decision(decision),
                Err(_message) => {
                    // 阶段 waterfall 出错只记录对应阶段错误（v2 run_phase_waterfall），
                    // 后续阶段跳过、本轮以 Failed 结算，不一律当成取消。
                    self.hook_failed = true;
                    self.cancel.cancel();
                }
            }
        }
        // waterfall 之后再发阶段事件（v2 run_phase：前置链→Before，后置链→After）。
        self.emit_stage(
            if result.is_none() {
                LoopStage::Before(phase)
            } else {
                LoopStage::After {
                    phase,
                    result: result.unwrap_or(PhaseResult::Failed),
                    skipped: None,
                    error: None,
                    tool_call_count: (phase == Phase::ModelRequest).then_some(tool_call_count),
                }
            },
            Some(self.turn_id()),
        )
        .await;
        if let Some(result) = result {
            self.phase_records.push(PhaseRecord {
                phase,
                result,
                skipped: None,
            });
        }
        Ok(())
    }

    async fn emit_stage(&self, stage: LoopStage, turn_id: Option<TurnId>) {
        if let Some(context) = self.host_context() {
            self.kernel.hooks.stage(stage, context, turn_id).await;
        }
    }

    async fn continuation(&mut self, view: &RunView) -> Result<Option<String>, KernelError> {
        let Some(context) = self.host_context() else {
            return Ok(None);
        };
        let decision = self
            .kernel
            .hooks
            .continuation(LoopContinuationInput {
                session_id: context.session_id,
                run_id: agent_runtime_contracts::execution_and_scheduling::RunId::new(
                    context.run_id.as_str().to_owned(),
                ),
                turn: self.projected_summary(view, true),
                turn_count: view.reply_count as usize,
                tool_call_count: view.calls.len(),
                error: None,
            })
            .await
            .map_err(|message| KernelError::new(KernelErrorCode::Internal, message))?;
        if decision.is_continue {
            Ok(decision.input.or_else(|| Some("continue".to_owned())))
        } else {
            Ok(None)
        }
    }

    /// 取消令牌收束时的终态：区分外部中断、扩展要求停止与 waterfall 出错。
    ///
    /// 外部中断（无 pending_stop／hook_failed）→ Cancelled（Interrupted）；
    /// 扩展要求停止（pending_stop）→ BudgetExceeded（Stopped，保留 Requested 等原因）；
    /// waterfall 出错（hook_failed）→ Failed。与 v2 的停止状态分类一致。
    fn stop_terminal(&self) -> RunTerminal {
        if self.hook_failed {
            RunTerminal::Failed
        } else if self.pending_stop.is_some() {
            RunTerminal::BudgetExceeded
        } else {
            RunTerminal::Cancelled
        }
    }

    fn terminal_outcome(&self, terminal: RunTerminal) -> (LoopOutcome, Option<StopReason>) {
        match terminal {
            RunTerminal::Completed => (LoopOutcome::Completed, None),
            RunTerminal::Cancelled => (LoopOutcome::Interrupted, None),
            RunTerminal::BudgetExceeded => (
                LoopOutcome::Stopped,
                self.pending_stop.clone().or(Some(StopReason::MaxTurns)),
            ),
            RunTerminal::Failed => (LoopOutcome::Failed, self.pending_stop.clone()),
        }
    }

    async fn drive(&mut self) -> Result<(), KernelError> {
        self.emit_snapshot().await;
        // 启动钩子是每个逻辑 Run 执行一次的副作用。仅在首次启动时执行：恢复会重建
        // 驱动，内存标志不足以防重，因此以耐久事实为准——Run 中已有 RunResumed 即表示
        // 它已被恢复过，不再重新执行 BeforeLoopStart／LoopStart。
        if !self.lifecycle_started {
            let view =
                read_view(self.kernel.store.as_ref(), &self.turn_id(), &self.run_id()).await?;
            if !view.resumed_before {
                // v2 run_turns：先 BeforeLoopStart waterfall，再发 LoopStart。
                self.lifecycle_hook(LoopLifecycleStage::BeforeLoopStart, &view)
                    .await?;
                self.emit_stage(LoopStage::LoopStart, None).await;
            }
            self.lifecycle_started = true;
        }
        loop {
            let view =
                read_view(self.kernel.store.as_ref(), &self.turn_id(), &self.run_id()).await?;
            // 持久化取消请求优先于易失令牌：恢复/接管后据此收束停泊 Run（含待审批 call）。
            if view.cancel_requested {
                self.cancel.cancel();
            }
            if let Some(terminal) = view.terminal {
                self.emit_terminal(terminal).await;
                return Ok(());
            }
            // 未闭合 call：先结算（含已跨门 call），取消必须在结算之后收束（B1）。
            if view.calls.iter().any(|call| !call.closed()) {
                match self.settle_batch(&view).await? {
                    BatchOutcome::Parked | BatchOutcome::Pending => return Ok(()),
                    BatchOutcome::Reconciling => return self.after_unknown().await,
                    BatchOutcome::Closed => {
                        if self.cancel.is_cancelled() {
                            return self.finalize(self.stop_terminal()).await;
                        }
                        if let Some(terminal) = self.steer_terminal() {
                            return self.finalize(terminal).await;
                        }
                        continue;
                    }
                }
            }
            // 无未闭合 call：门前取消直接 Cancelled（此时无跨门 call）。
            if self.cancel.is_cancelled() {
                return self.finalize(self.stop_terminal()).await;
            }
            // 预算检查：达到硬上界不再发送模型。
            if let Some(terminal) = self.budget_terminal(&view)? {
                return self.finalize(terminal).await;
            }
            // v2 turn_start：先 BeforeTurnStart waterfall，再发 TurnStart。
            self.lifecycle_hook(LoopLifecycleStage::BeforeTurnStart, &view)
                .await?;
            self.emit_stage(LoopStage::TurnStart, Some(self.turn_id()))
                .await;
            if self.cancel.is_cancelled() {
                return self.finalize(self.stop_terminal()).await;
            }
            // 装配＋完整性校验。
            self.phase_hook(Phase::ContextAssembly, None, &view).await?;
            if self.cancel.is_cancelled() {
                return self.finalize(self.stop_terminal()).await;
            }
            let assembled = match self.assemble().await {
                Ok(assembled) => assembled,
                Err(error) if error.code == KernelErrorCode::ContextContractViolation => {
                    return self.finalize(RunTerminal::Failed).await;
                }
                Err(error) => return Err(error),
            };
            self.phase_hook(Phase::ContextAssembly, Some(PhaseResult::Completed), &view)
                .await?;
            if self.cancel.is_cancelled() {
                return self.finalize(self.stop_terminal()).await;
            }
            self.phase_hook(Phase::ModelRequest, None, &view).await?;
            if self.cancel.is_cancelled() {
                return self.finalize(self.stop_terminal()).await;
            }
            // 发包前屏障。
            let barrier = match self.barrier(&view).await {
                Ok(barrier) => barrier,
                Err(error) => match error.code {
                    KernelErrorCode::BudgetExceeded => {
                        return self.finalize(RunTerminal::BudgetExceeded).await;
                    }
                    KernelErrorCode::BarrierNeedsReconciliation => {
                        return self.after_unknown().await;
                    }
                    KernelErrorCode::StaleRun | KernelErrorCode::RunTerminated => return Ok(()),
                    _ => return self.finalize(RunTerminal::Failed).await,
                },
            };
            // 模型步骤。
            match self.model_step(&view, assembled, barrier).await? {
                ModelOutcome::Cancelled => return self.finalize(self.stop_terminal()).await,
                ModelOutcome::Failed => return self.finalize(RunTerminal::Failed).await,
                ModelOutcome::NoTools => {
                    let completed =
                        read_view(self.kernel.store.as_ref(), &self.turn_id(), &self.run_id())
                            .await?;
                    self.phase_hook(
                        Phase::ModelRequest,
                        Some(PhaseResult::Completed),
                        &completed,
                    )
                    .await?;
                    self.phase_hook(
                        Phase::ToolExecution,
                        Some(PhaseResult::NotExecuted),
                        &completed,
                    )
                    .await?;
                    // v2 turn_end：先发 TurnEnd，再 AfterTurnEnd waterfall。
                    self.emit_stage(LoopStage::TurnEnd, Some(self.turn_id()))
                        .await;
                    self.lifecycle_hook(LoopLifecycleStage::AfterTurnEnd, &completed)
                        .await?;
                    if self.cancel.is_cancelled() {
                        return self.finalize(self.stop_terminal()).await;
                    }
                    if let Some(input) = self.continuation(&completed).await? {
                        self.input = input;
                        continue;
                    }
                    return self.finalize(RunTerminal::Completed).await;
                }
                ModelOutcome::Tools => {
                    let view =
                        read_view(self.kernel.store.as_ref(), &self.turn_id(), &self.run_id())
                            .await?;
                    self.phase_hook(Phase::ModelRequest, Some(PhaseResult::Completed), &view)
                        .await?;
                    self.phase_hook(Phase::ToolExecution, None, &view).await?;
                    if self.cancel.is_cancelled() {
                        return self.finalize(self.stop_terminal()).await;
                    }
                    match self.settle_batch(&view).await? {
                        BatchOutcome::Parked | BatchOutcome::Pending => return Ok(()),
                        BatchOutcome::Reconciling => return self.after_unknown().await,
                        BatchOutcome::Closed => {
                            let settled = read_view(
                                self.kernel.store.as_ref(),
                                &self.turn_id(),
                                &self.run_id(),
                            )
                            .await?;
                            self.phase_hook(
                                Phase::ToolExecution,
                                Some(PhaseResult::Completed),
                                &settled,
                            )
                            .await?;
                            // v2 turn_end：先发 TurnEnd，再 AfterTurnEnd waterfall。
                            self.emit_stage(LoopStage::TurnEnd, Some(self.turn_id()))
                                .await;
                            self.lifecycle_hook(LoopLifecycleStage::AfterTurnEnd, &settled)
                                .await?;
                            if self.cancel.is_cancelled() {
                                return self.finalize(self.stop_terminal()).await;
                            }
                            if let Some(terminal) = self.steer_terminal() {
                                return self.finalize(terminal).await;
                            }
                            continue;
                        }
                    }
                }
            }
        }
    }

    /// OutcomeUnknown 收尾：取消时 Cancelled 终态（不改写 Unknown），否则停在对账态。
    async fn after_unknown(&mut self) -> Result<(), KernelError> {
        if self.cancel.is_cancelled() {
            return self.finalize(self.stop_terminal()).await;
        }
        self.kernel.mark_parked(&self.run_id());
        self.emit_snapshot().await;
        Ok(())
    }

    /// 批次闭合后的插队/转向检查。
    fn steer_terminal(&self) -> Option<RunTerminal> {
        match self.kernel.peek_steer(&self.turn_id())?.intent {
            agent_runtime_contracts::agent_kernel::SteerIntent::Interject => {
                Some(RunTerminal::Completed)
            }
            agent_runtime_contracts::agent_kernel::SteerIntent::Redirect => {
                Some(RunTerminal::Cancelled)
            }
            agent_runtime_contracts::agent_kernel::SteerIntent::AfterTurn => None,
        }
    }

    // ---- 装配与屏障 ----

    async fn load_revision(&self) -> Result<u64, KernelError> {
        let snapshot = self
            .kernel
            .store
            .load(agent_runtime_contracts::agent_kernel::LoadRun {
                turn_id: self.turn_id(),
                run_id: self.run_id(),
            })
            .await?;
        Ok(snapshot.revision)
    }

    async fn assemble(&self) -> Result<AssembledContext, KernelError> {
        let revision = self.load_revision().await?;
        let assembled = self
            .kernel
            .assembler
            .assemble(AssembleRequest {
                turn_id: self.turn_id(),
                run_id: self.run_id(),
                binding: self.lease.binding.clone(),
                source_revision: Revision(revision),
                input: self.input.clone(),
            })
            .await?;
        let projection =
            super::view::read_turn_projection(self.kernel.store.as_ref(), &self.turn_id()).await?;
        self.validate_assembly(&assembled, &projection, revision)?;
        Ok(assembled)
    }

    /// AssemblyValidator：来源修订、事实引用、每个 call 的持久结果完整性。
    fn validate_assembly(
        &self,
        assembled: &AssembledContext,
        projection: &super::view::TurnProjection,
        revision: u64,
    ) -> Result<(), KernelError> {
        let violation =
            |message: &str| KernelError::new(KernelErrorCode::ContextContractViolation, message);
        if assembled.source_revision != Revision(revision) {
            return Err(violation(
                "assembled source_revision does not match the Turn revision",
            ));
        }
        if assembled.tool_catalog_digest != self.lease.binding.tool_catalog_digest {
            return Err(violation(
                "assembled tool catalog digest drifted from the RunBinding",
            ));
        }
        // 引用事实须属于同 Turn 已提交逻辑历史（跨 Run，M4）。
        let mut seen = std::collections::HashSet::new();
        for fact_id in &assembled.referenced_facts {
            if !projection.fact_ids.contains(fact_id) {
                return Err(violation(
                    "assembled context references an uncommitted fact",
                ));
            }
            if !seen.insert(fact_id.clone()) {
                return Err(violation("assembled context references a duplicate fact"));
            }
        }
        // 每个已发起 call 必须保留其持久结果；不得伪造未提交结果。
        for (call_id, outcome) in &projection.call_outcomes {
            let found = assembled
                .call_outcomes
                .iter()
                .find(|(candidate, _)| candidate == call_id);
            match found {
                Some((_, projected)) if projected == outcome => {}
                _ => {
                    return Err(violation(
                        "assembled context dropped or altered a durable call outcome",
                    ));
                }
            }
        }
        for (call_id, _) in &assembled.call_outcomes {
            if !projection
                .call_outcomes
                .iter()
                .any(|(candidate, _)| candidate == call_id)
            {
                return Err(violation("assembled context fabricated a call outcome"));
            }
        }
        Ok(())
    }

    async fn barrier(&self, view: &RunView) -> Result<BarrierReceipt, KernelError> {
        let locally_returned: Vec<LocalOutcomeEvidence> = view
            .calls
            .iter()
            .filter_map(|call| {
                call.outcome.as_ref().map(|outcome| LocalOutcomeEvidence {
                    call_id: call.call_id.clone(),
                    result_digest: outcome.result_digest.clone(),
                    permit_id: outcome.permit_id.clone(),
                    receipt_digest: None,
                })
            })
            .collect();
        // 屏障/装配窗口遇 RevisionConflict 有界重读（M5），不直接 Failed。
        for _ in 0..MAX_WRITE_RETRIES {
            let revision = self.load_revision().await?;
            match self
                .kernel
                .store
                .assert_pre_send_barrier(BarrierRequest {
                    turn_id: self.turn_id(),
                    run_id: self.run_id(),
                    fencing_token: self.lease.fencing_token,
                    expected_revision: Revision(revision),
                    binding_digest: self.binding_digest.clone(),
                    reply_fact_id: view.reply_fact_id(),
                    locally_returned: locally_returned.clone(),
                })
                .await
            {
                Ok(receipt) => return Ok(receipt),
                Err(error) if error.code == KernelErrorCode::RevisionConflict => continue,
                Err(error) => return Err(error),
            }
        }
        Err(KernelError::new(
            KernelErrorCode::Internal,
            "pre-send barrier retry budget exhausted",
        ))
    }

    fn budget_terminal(&self, view: &RunView) -> Result<Option<RunTerminal>, KernelError> {
        let limits = &self.lease.binding.limits;
        if let Some(max_turns) = limits.max_turns
            && view.reply_count >= max_turns
        {
            return Ok(Some(RunTerminal::BudgetExceeded));
        }
        if let Some(max_tokens) = limits.max_total_tokens
            && view.used_tokens >= max_tokens
        {
            return Ok(Some(RunTerminal::BudgetExceeded));
        }
        if let Some(total_time_ms) = limits.total_time_ms
            && let Some(admitted_at) = &view.admitted_at
        {
            let start = chrono::DateTime::parse_from_rfc3339(&admitted_at.0)
                .map_err(|_| {
                    KernelError::new(KernelErrorCode::InvalidInput, "admitted_at is not RFC 3339")
                })?
                .with_timezone(&Utc);
            let elapsed = Utc::now().signed_duration_since(start).num_milliseconds();
            let bound = i64::try_from(total_time_ms).map_err(|_| {
                KernelError::new(KernelErrorCode::InvalidRunLimits, "total_time_ms overflow")
            })?;
            if elapsed > bound {
                return Ok(Some(RunTerminal::BudgetExceeded));
            }
        }
        Ok(None)
    }

    // ---- 模型步骤 ----

    async fn model_step(
        &mut self,
        view: &RunView,
        assembled: AssembledContext,
        barrier: BarrierReceipt,
    ) -> Result<ModelOutcome, KernelError> {
        if self.cancel.is_cancelled() {
            return Ok(ModelOutcome::Cancelled);
        }
        let _capabilities = self
            .kernel
            .model
            .capabilities(ModelCapabilityQuery {
                binding: self.lease.binding.model.clone(),
            })
            .await?;
        let attempt_id = AttemptId::new(self.next_id("attempt")?);
        let model_request_id = format!("mreq-{}-{}", self.run_id().as_str(), view.reply_count);
        // ModelBinding 无 schema_version 字段：信封用候选默认 1（待冻结）。
        let binding_digest = digest::domain_digest(
            MODEL_BINDING_DOMAIN,
            digest::CANDIDATE_SCHEMA_VERSION,
            &serde_json::to_value(&self.lease.binding.model).map_err(|_| {
                KernelError::new(KernelErrorCode::Internal, "model binding projection failed")
            })?,
        )?;
        let observer: Arc<dyn BeforeSendObserver> = Arc::new(KernelObserver {
            events: self.kernel.events.clone(),
            turn_id: self.turn_id(),
            run_id: self.run_id(),
        });
        let prepared = self
            .kernel
            .model
            .prepare(
                PrepareModelCall {
                    schema_version: 1,
                    turn_id: self.turn_id(),
                    run_id: self.run_id(),
                    attempt_id: attempt_id.clone(),
                    model_request_id: model_request_id.clone(),
                    binding: self.lease.binding.model.clone(),
                    binding_digest,
                    context: assembled,
                    barrier,
                    continuation: None,
                },
                observer,
            )
            .await?;
        let mut stream = prepared.stream(self.cancel.clone());
        let mut reply: Option<ModelReply> = None;
        let mut exposed = false;
        let mut stream_error: Option<KernelError> = None;
        while let Some(chunk) = stream.next().await {
            match chunk {
                Ok(ModelChunk::Delta(delta)) => {
                    exposed = true;
                    let _ = self.kernel.events.ephemeral(delta.clone()).await;
                    self.kernel.emit(RuntimeSignal::Delta(RuntimeDelta {
                        run_id: delta.run_id,
                        attempt_id: delta.attempt_id,
                        segment_id: delta.segment_id,
                        segment_seq: delta.segment_seq,
                        kind: delta.kind,
                        payload: delta.payload.content.to_string(),
                    }));
                }
                Ok(ModelChunk::BlockCompleted(_)) => {
                    exposed = true;
                }
                Ok(ModelChunk::Finish(complete)) => {
                    reply = Some(complete);
                    break;
                }
                Err(error) => {
                    stream_error = Some(error);
                    break;
                }
            }
        }
        drop(stream);
        if let Some(reply) = reply {
            if reply.finish == ModelFinish::Cancelled || self.cancel.is_cancelled() {
                return Ok(ModelOutcome::Cancelled);
            }
            if reply.attempt_id != attempt_id || reply.model_request_id != model_request_id {
                return Ok(ModelOutcome::Failed);
            }
            let calls: Vec<CallId> = reply
                .tool_calls
                .iter()
                .map(|intent| intent.call_id.clone())
                .collect();
            // 完整回复＋全部意图同一原子批次提交（任何提交门之前）。
            self.commit(vec![DurableFact::ModelResponseCommitted {
                model_request_id,
                attempt_id,
                content: reply.content.clone(),
                calls,
                tool_calls: reply.tool_calls.clone(),
                usage: reply.usage,
            }])
            .await?;
            if reply.tool_calls.is_empty() {
                Ok(ModelOutcome::NoTools)
            } else {
                Ok(ModelOutcome::Tools)
            }
        } else {
            let error = stream_error.unwrap_or_else(|| {
                KernelError::new(
                    KernelErrorCode::Internal,
                    "model stream ended without a complete reply",
                )
            });
            if self.cancel.is_cancelled() || error.code == KernelErrorCode::Cancelled {
                return Ok(ModelOutcome::Cancelled);
            }
            // 重发红线：正文已曝光或证据未知时不自动完整重发；p5 不做自动 Run 级重试。
            let _ = exposed;
            Ok(ModelOutcome::Failed)
        }
    }

    // ---- 工具批次结算 ----

    async fn settle_batch(&mut self, view: &RunView) -> Result<BatchOutcome, KernelError> {
        let mut executions: Vec<(PreparedToolCall, ExecutionPermit)> = Vec::new();
        let mut immediate: Vec<(
            CallId,
            ToolOutcome,
            Option<core_contracts::agent_kernel::PermitId>,
        )> = Vec::new();
        let mut unknown = false;
        let mut pending = false;
        for call in &view.calls {
            if call.closed() {
                continue;
            }
            // 已跨门 call 必须先对账（B1）：取消不得把跨门 call 记为 Cancelled(permit=None)。
            if call.crossed_without_outcome() {
                let permit = call.permit.as_ref().ok_or_else(|| {
                    KernelError::new(KernelErrorCode::Internal, "crossed gate without permit")
                })?;
                match self.reconcile_receipt(&call.call_id, permit).await {
                    ReceiptResolution::Outcome(outcome) => immediate.push((
                        call.call_id.clone(),
                        outcome,
                        Some(permit.permit_id.clone()),
                    )),
                    ReceiptResolution::Pending => pending = true,
                    ReceiptResolution::Unknown => {
                        unknown = true;
                        immediate.push((
                            call.call_id.clone(),
                            self.unknown_outcome(call),
                            Some(permit.permit_id.clone()),
                        ));
                    }
                }
                continue;
            }
            // 门前 call：取消才记 Cancelled 零执行。
            if self.cancel.is_cancelled() {
                immediate.push((
                    call.call_id.clone(),
                    ToolOutcome::Cancelled(CancellationData {
                        reason: "cancel-before-gate".to_string(),
                    }),
                    None,
                ));
                continue;
            }
            // 准备（恢复用持久 CallPrepared；活体用持久回复意图）。
            let prepared = match self.prepared_for(call, &view.reply_intents).await? {
                Some(prepared) => prepared,
                None => {
                    immediate.push((
                        call.call_id.clone(),
                        ToolOutcome::Failed(ToolFailureData {
                            error_kind: "prepare-failed".to_string(),
                            message: "tool preparation failed".to_string(),
                        }),
                        None,
                    ));
                    continue;
                }
            };
            // 裁决（审批分流）。
            let grant = match self.decide_or_approve(call, &prepared).await? {
                DecisionFlow::Grant(grant) => grant,
                DecisionFlow::Outcome(outcome) => {
                    immediate.push((call.call_id.clone(), outcome, None));
                    continue;
                }
                DecisionFlow::Parked => return Ok(BatchOutcome::Parked),
            };
            // 门前取消：裁决期间到达的取消使调用以 Cancelled 收尾，不开门、不执行。
            if self.cancel.is_cancelled() {
                immediate.push((
                    call.call_id.clone(),
                    ToolOutcome::Cancelled(CancellationData {
                        reason: "cancel-before-gate".to_string(),
                    }),
                    None,
                ));
                continue;
            }
            let permit = self.gate(&prepared, &grant).await?;
            executions.push((prepared, permit));
        }
        // 单写者按槽提交即时结果（Denied/Cancelled/Unknown/prepare-failed）。
        for (call_id, outcome, permit_id) in immediate {
            self.commit_outcome(&call_id, outcome, permit_id).await?;
        }
        // 执行：声明并发者并行，独占者串行；结果回到同一结算入口。
        let results = self.execute_all(executions).await;
        for call in &view.calls {
            if let Some((permit, result)) = results.get(&call.call_id) {
                let resolution = match result {
                    Ok(report) => ReceiptResolution::Outcome(report.receipt.outcome.clone()),
                    Err(_) => self.reconcile_receipt(&call.call_id, permit).await,
                };
                match resolution {
                    ReceiptResolution::Outcome(outcome) => {
                        self.commit_outcome(&call.call_id, outcome, Some(permit.permit_id.clone()))
                            .await?;
                    }
                    ReceiptResolution::Pending => pending = true,
                    ReceiptResolution::Unknown => {
                        unknown = true;
                        self.commit_outcome(
                            &call.call_id,
                            self.unknown_outcome(call),
                            Some(permit.permit_id.clone()),
                        )
                        .await?;
                    }
                }
            }
        }
        if pending {
            return Ok(BatchOutcome::Pending);
        }
        if unknown {
            return Ok(BatchOutcome::Reconciling);
        }
        Ok(BatchOutcome::Closed)
    }

    /// 准备一个 call：优先持久 CallPrepared（恢复），否则用模型意图 prepare_and_gate。
    async fn prepared_for(
        &mut self,
        call: &CallView,
        intents: &[core_contracts::agent_kernel::ToolCallIntent],
    ) -> Result<Option<PreparedToolCall>, KernelError> {
        if let Some(data) = &call.prepared {
            return Ok(Some(self.rebuild_prepared(call, data).await?));
        }
        // 意图已随回复持久化：接管可从持久意图重新 prepare 并核验进门。
        let intent = intents.iter().find(|intent| intent.call_id == call.call_id);
        let Some(intent) = intent else {
            return Err(KernelError::new(
                KernelErrorCode::InvalidInput,
                "call intent is absent from the persisted reply",
            ));
        };
        let prepared = self
            .kernel
            .tools
            .prepare_and_gate(PrepareToolCall {
                turn_id: self.turn_id(),
                run_id: self.run_id(),
                call_id: call.call_id.clone(),
                tool_name: intent.tool_name.clone(),
                arguments: intent.arguments.clone(),
                tool_catalog_digest: self.lease.binding.tool_catalog_digest.clone(),
            })
            .await;
        match prepared {
            Ok(prepared) => {
                self.commit(vec![DurableFact::CallPrepared {
                    call_id: prepared.call_id.clone(),
                    tool_name: prepared.tool_name.clone(),
                    final_args: prepared.final_args.clone(),
                    args_digest: prepared.args_digest.clone(),
                    tool_binding_digest: prepared.tool_binding_digest.clone(),
                }])
                .await?;
                Ok(Some(prepared))
            }
            Err(_) => Ok(None),
        }
    }

    /// 从持久 CallPrepared＋固定目录重建 PreparedToolCall。
    async fn rebuild_prepared(
        &self,
        call: &CallView,
        data: &super::view::PreparedData,
    ) -> Result<PreparedToolCall, KernelError> {
        let catalog = self
            .kernel
            .tools
            .catalog(ToolCatalogQuery {
                run_id: self.run_id(),
            })
            .await?;
        if catalog.catalog_digest != self.lease.binding.tool_catalog_digest {
            return Err(KernelError::new(
                KernelErrorCode::BindingChanged,
                "tool catalog drifted from the fixed RunBinding",
            ));
        }
        let definition = catalog
            .tools
            .iter()
            .find(|tool| tool.tool_name == data.tool_name)
            .ok_or_else(|| {
                KernelError::new(
                    KernelErrorCode::BindingChanged,
                    "tool is absent from the fixed catalog",
                )
            })?;
        Ok(PreparedToolCall {
            run_id: self.run_id(),
            turn_id: self.turn_id(),
            call_id: call.call_id.clone(),
            tool_name: data.tool_name.clone(),
            final_args: data.final_args.clone(),
            args_digest: data.args_digest.clone(),
            tool_binding_digest: data.tool_binding_digest.clone(),
            execution_mode: definition.execution_mode,
            idempotency: definition.idempotency,
            receipt_query: definition.receipt_query,
        })
    }

    /// 裁决或审批分流。
    async fn decide_or_approve(
        &mut self,
        call: &CallView,
        prepared: &PreparedToolCall,
    ) -> Result<DecisionFlow, KernelError> {
        // 已有未解决审批：恢复 resolve。
        if let Some(approval) = &call.approval
            && call.approval_resolution.is_none()
        {
            return match self.wait_approval(approval).await? {
                ApprovalFlow::Parked => Ok(DecisionFlow::Parked),
                ApprovalFlow::Grant(grant) => Ok(DecisionFlow::Grant(grant)),
                ApprovalFlow::Outcome(outcome) => Ok(DecisionFlow::Outcome(outcome)),
            };
        }
        // 已解决审批但未开门：沿用终态。
        if let Some(resolution) = &call.approval_resolution {
            return Ok(match resolution {
                ApprovalResolution::Approved(grant) => DecisionFlow::Grant(grant.clone()),
                ApprovalResolution::Pending => match call.approval.as_ref() {
                    Some(approval) => match self.wait_approval(approval).await? {
                        ApprovalFlow::Parked => DecisionFlow::Parked,
                        ApprovalFlow::Grant(grant) => DecisionFlow::Grant(grant),
                        ApprovalFlow::Outcome(outcome) => DecisionFlow::Outcome(outcome),
                    },
                    None => {
                        DecisionFlow::Outcome(denied(DenialReason::Rejected, "approval missing"))
                    }
                },
                ApprovalResolution::Denied => {
                    DecisionFlow::Outcome(denied(DenialReason::Rejected, "approval denied"))
                }
                ApprovalResolution::Expired => {
                    DecisionFlow::Outcome(denied(DenialReason::ApprovalExpired, "approval expired"))
                }
                ApprovalResolution::Revoked => {
                    DecisionFlow::Outcome(denied(DenialReason::GrantRevoked, "approval revoked"))
                }
                ApprovalResolution::Cancelled => {
                    DecisionFlow::Outcome(ToolOutcome::Cancelled(CancellationData {
                        reason: "approval-cancelled".to_string(),
                    }))
                }
            });
        }
        let decision = self
            .kernel
            .policy
            .decide(PolicyDecisionRequest {
                turn_id: self.turn_id(),
                run_id: self.run_id(),
                call_id: call.call_id.clone(),
                subject: self.lease.binding.subject.clone(),
                subject_digest: self.lease.binding.subject_digest.clone(),
                final_args: prepared.final_args.clone(),
                args_digest: prepared.args_digest.clone(),
                tool_binding_digest: prepared.tool_binding_digest.clone(),
                policy_generation: self.lease.binding.policy_generation,
                permission_boundary_digest: self.lease.binding.permission_boundary_digest.clone(),
            })
            .await?;
        match decision {
            PolicyDecision::Allow(grant) => Ok(DecisionFlow::Grant(Box::new(grant))),
            PolicyDecision::Deny(fact) => {
                Ok(DecisionFlow::Outcome(ToolOutcome::Denied(DenialData {
                    reason: fact.reason,
                    message: fact.message,
                })))
            }
            PolicyDecision::NeedApproval(approval) => {
                self.commit(vec![
                    DurableFact::ApprovalPending {
                        approval: approval.clone(),
                    },
                    DurableFact::WaitingExternal {
                        approval_id: approval.approval_id.clone(),
                    },
                ])
                .await?;
                self.kernel.mark_parked(&self.run_id());
                self.emit_snapshot().await;
                match self.wait_approval(&approval).await? {
                    ApprovalFlow::Parked => Ok(DecisionFlow::Parked),
                    ApprovalFlow::Grant(grant) => Ok(DecisionFlow::Grant(grant)),
                    ApprovalFlow::Outcome(outcome) => Ok(DecisionFlow::Outcome(outcome)),
                }
            }
        }
    }

    /// resolve 审批并持久化终态；Pending 时保持 WaitingExternal。
    async fn wait_approval(
        &mut self,
        approval: &core_contracts::agent_kernel::ApprovalRef,
    ) -> Result<ApprovalFlow, KernelError> {
        let resolution = self
            .kernel
            .policy
            .resolve(ResolveApproval {
                approval_id: approval.approval_id.clone(),
                turn_id: self.turn_id(),
                run_id: self.run_id(),
                operation_id: OperationId::new(format!(
                    "resolve-{}-{}",
                    self.run_id().as_str(),
                    approval.approval_id.as_str()
                )),
            })
            .await?;
        match resolution {
            ApprovalResolution::Pending => Ok(ApprovalFlow::Parked),
            ApprovalResolution::Approved(grant) => {
                self.commit(vec![DurableFact::ApprovalResolved {
                    approval_id: approval.approval_id.clone(),
                    resolution: ApprovalResolution::Approved(grant.clone()),
                }])
                .await?;
                Ok(ApprovalFlow::Grant(grant))
            }
            ApprovalResolution::Denied => {
                self.commit(vec![DurableFact::ApprovalResolved {
                    approval_id: approval.approval_id.clone(),
                    resolution: ApprovalResolution::Denied,
                }])
                .await?;
                Ok(ApprovalFlow::Outcome(denied(
                    DenialReason::Rejected,
                    "approval denied",
                )))
            }
            ApprovalResolution::Expired => {
                self.commit(vec![DurableFact::ApprovalResolved {
                    approval_id: approval.approval_id.clone(),
                    resolution: ApprovalResolution::Expired,
                }])
                .await?;
                Ok(ApprovalFlow::Outcome(denied(
                    DenialReason::ApprovalExpired,
                    "approval expired",
                )))
            }
            ApprovalResolution::Revoked => {
                self.commit(vec![DurableFact::ApprovalResolved {
                    approval_id: approval.approval_id.clone(),
                    resolution: ApprovalResolution::Revoked,
                }])
                .await?;
                Ok(ApprovalFlow::Outcome(denied(
                    DenialReason::GrantRevoked,
                    "approval revoked",
                )))
            }
            ApprovalResolution::Cancelled => {
                self.commit(vec![DurableFact::ApprovalResolved {
                    approval_id: approval.approval_id.clone(),
                    resolution: ApprovalResolution::Cancelled,
                }])
                .await?;
                Ok(ApprovalFlow::Outcome(ToolOutcome::Cancelled(
                    CancellationData {
                        reason: "approval-cancelled".to_string(),
                    },
                )))
            }
        }
    }

    /// 原子执行提交门：唯一许可消费点；RevisionConflict 有界重试。
    async fn gate(
        &mut self,
        prepared: &PreparedToolCall,
        grant: &ExecutionGrant,
    ) -> Result<ExecutionPermit, KernelError> {
        let operation_id = OperationId::new(self.next_id("gate")?);
        let request_digest = digest::domain_digest(
            GATE_DOMAIN,
            REQUEST_SCHEMA_VERSION,
            &serde_json::json!({
                "turn_id": self.turn_id(),
                "run_id": self.run_id(),
                "call_id": prepared.call_id,
                "grant_id": grant.grant_id,
                "subject_digest": self.lease.binding.subject_digest,
                "args_digest": prepared.args_digest,
                "tool_binding_digest": prepared.tool_binding_digest,
                "permission_boundary_digest": self.lease.binding.permission_boundary_digest,
                "operation_id": operation_id,
            }),
        )?;
        for _ in 0..MAX_WRITE_RETRIES {
            let revision = self.load_revision().await?;
            let request = core_contracts::agent_kernel::OpenExecutionGate {
                schema_version: 1,
                turn_id: self.turn_id(),
                run_id: self.run_id(),
                call_id: prepared.call_id.clone(),
                subject_digest: self.lease.binding.subject_digest.clone(),
                grant_id: grant.grant_id.clone(),
                expected_revision: Revision(revision),
                fencing_token: self.lease.fencing_token,
                binding_digest: self.binding_digest.clone(),
                args_digest: prepared.args_digest.clone(),
                tool_binding_digest: prepared.tool_binding_digest.clone(),
                permission_boundary_digest: self.lease.binding.permission_boundary_digest.clone(),
                operation_id: operation_id.clone(),
                request_digest: request_digest.clone(),
            };
            match self.kernel.store.open_execution_gate(request).await {
                Ok(permit) => return Ok(permit),
                Err(error) if error.code == KernelErrorCode::RevisionConflict => continue,
                Err(error) => return Err(error),
            }
        }
        Err(KernelError::new(
            KernelErrorCode::Internal,
            "execution gate retry budget exhausted",
        ))
    }

    /// 执行：并发组 join_all，独占组串行；执行闭包不写历史。
    async fn execute_all(
        &self,
        executions: Vec<(PreparedToolCall, ExecutionPermit)>,
    ) -> HashMap<CallId, (ExecutionPermit, Result<ToolExecutionReport, KernelError>)> {
        let mut results = HashMap::new();
        let mut concurrent = Vec::new();
        for (prepared, permit) in executions {
            if prepared.execution_mode
                == agent_runtime_contracts::agent_kernel::ToolExecutionMode::Concurrent
            {
                concurrent.push((prepared, permit));
            } else {
                let report = self.execute_one(&prepared, &permit).await;
                results.insert(prepared.call_id.clone(), (permit, report));
            }
        }
        let futures = concurrent.into_iter().map(|(prepared, permit)| {
            let driver_tools = self.kernel.tools.clone();
            let cancel = self.cancel.clone();
            async move {
                let report = driver_tools
                    .commit_and_execute(ExecuteToolCall {
                        prepared: prepared.clone(),
                        permit: permit.clone(),
                        idempotency_key: Some(format!("idem-{}", prepared.call_id.as_str())),
                        cancellation: cancel,
                    })
                    .await;
                (prepared.call_id.clone(), (permit, report))
            }
        });
        for (call_id, entry) in join_all(futures).await {
            results.insert(call_id, entry);
        }
        results
    }

    async fn execute_one(
        &self,
        prepared: &PreparedToolCall,
        permit: &ExecutionPermit,
    ) -> Result<ToolExecutionReport, KernelError> {
        self.kernel
            .tools
            .commit_and_execute(ExecuteToolCall {
                prepared: prepared.clone(),
                permit: permit.clone(),
                idempotency_key: Some(format!("idem-{}", prepared.call_id.as_str())),
                cancellation: self.cancel.clone(),
            })
            .await
    }

    /// 跨门回执对账：Confirmed→真实结果；NotExecuted→Cancelled；其余→None（Unknown）。
    async fn reconcile_receipt(
        &self,
        call_id: &CallId,
        permit: &ExecutionPermit,
    ) -> ReceiptResolution {
        match self
            .kernel
            .tools
            .query_receipt(ToolReceiptQuery {
                call_id: call_id.clone(),
                permit_id: permit.permit_id.clone(),
                idempotency_key: Some(format!("idem-{}", call_id.as_str())),
            })
            .await
        {
            Ok(ReceiptQueryResult::Confirmed(receipt)) => {
                ReceiptResolution::Outcome(receipt.outcome)
            }
            Ok(ReceiptQueryResult::NotExecuted(_)) => {
                ReceiptResolution::Outcome(ToolOutcome::Cancelled(CancellationData {
                    reason: "proven-not-executed".to_string(),
                }))
            }
            // Pending＝仍在执行：保持等待，不持久化 OutcomeUnknown（M1）。
            Ok(ReceiptQueryResult::Pending) => ReceiptResolution::Pending,
            Ok(ReceiptQueryResult::Unknown) | Err(_) => ReceiptResolution::Unknown,
        }
    }

    fn unknown_outcome(&self, call: &CallView) -> ToolOutcome {
        let queryable = call.prepared.is_some();
        ToolOutcome::OutcomeUnknown(UnknownOutcomeData {
            reason: "receipt-unavailable".to_string(),
            discovered_at: now_timestamp(),
            receipt_queryable: queryable,
        })
    }

    async fn commit_outcome(
        &mut self,
        call_id: &CallId,
        outcome: ToolOutcome,
        permit_id: Option<core_contracts::agent_kernel::PermitId>,
    ) -> Result<CommitReceipt, KernelError> {
        let result_digest = digest::tool_outcome_digest(&outcome)?;
        self.commit(vec![DurableFact::ToolOutcomeCommitted {
            call_id: call_id.clone(),
            permit_id,
            outcome,
            result_digest,
        }])
        .await
    }

    // ---- 原子提交与发布 ----

    fn next_id(&mut self, prefix: &str) -> Result<String, KernelError> {
        self.seq = self.seq.checked_add(1).ok_or_else(|| {
            KernelError::new(
                KernelErrorCode::ResourceExhausted,
                "driver sequence overflow",
            )
        })?;
        Ok(format!(
            "{prefix}-{}-{}-{}",
            self.run_id().as_str(),
            self.lease.fencing_token.0,
            self.seq
        ))
    }

    /// 原子提交一批事实；RevisionConflict/CommitUnknown 以同 operation_id 有界重试。
    async fn commit(&mut self, payloads: Vec<DurableFact>) -> Result<CommitReceipt, KernelError> {
        let operation_id = OperationId::new(self.next_id("op")?);
        let mut facts = Vec::new();
        facts.try_reserve(payloads.len()).map_err(|_| {
            KernelError::new(
                KernelErrorCode::ResourceExhausted,
                "unable to allocate the fact batch",
            )
        })?;
        for (index, payload) in payloads.iter().enumerate() {
            let fact_id = FactId::new(format!(
                "f-{}-{}-{}-{}",
                self.run_id().as_str(),
                self.lease.fencing_token.0,
                self.seq,
                index
            ));
            facts.push(NewFact {
                fact_id,
                kind: payload.kind(),
                payload_digest: digest::fact_payload_digest(payload)?,
                payload: payload.clone(),
                occurred_at: now_timestamp(),
            });
        }
        let request_digest = digest::domain_digest(
            COMMIT_DOMAIN,
            REQUEST_SCHEMA_VERSION,
            &serde_json::json!({
                "turn_id": self.turn_id(),
                "run_id": self.run_id(),
                "operation_id": operation_id,
                "facts": facts,
            }),
        )?;
        for _ in 0..MAX_WRITE_RETRIES {
            let revision = self.load_revision().await?;
            let request = CommitFacts {
                schema_version: 1,
                turn_id: self.turn_id(),
                run_id: self.run_id(),
                expected_revision: Revision(revision),
                fencing_token: self.lease.fencing_token,
                binding_digest: self.binding_digest.clone(),
                operation_id: operation_id.clone(),
                request_digest: request_digest.clone(),
                facts: facts.clone(),
            };
            match self.kernel.store.commit(request).await {
                Ok(receipt) => {
                    self.publish(&receipt, &payloads).await;
                    return Ok(receipt);
                }
                Err(error)
                    if error.code == KernelErrorCode::RevisionConflict
                        || error.code == KernelErrorCode::CommitUnknown =>
                {
                    continue;
                }
                Err(error) => return Err(error),
            }
        }
        Err(KernelError::new(
            KernelErrorCode::Internal,
            "commit retry budget exhausted",
        ))
    }

    /// 事实提交后发布公开投影；失败登记 PublicationGap，不回滚源事实。
    async fn publish(&self, receipt: &CommitReceipt, payloads: &[DurableFact]) {
        for (index, payload) in payloads.iter().enumerate() {
            let Some(fact_id) = receipt.fact_ids.get(index) else {
                continue;
            };
            let Some(offset) = u64::try_from(index).ok() else {
                continue;
            };
            let Some(seq) = receipt.first_commit_seq.0.checked_add(offset) else {
                continue;
            };
            let wire_payload = match serde_json::to_value(payload) {
                Ok(value) => value,
                Err(_) => continue,
            };
            // 经白名单投影器映射到已登记公开类型与固定 projection_version；
            // 未登记/内部事实 Suppress，不写 journal（与生产 SseEventSink 闸门一致）。
            let fact_digest = match digest::domain_digest(
                FACT_PAYLOAD_DOMAIN,
                CANDIDATE_SCHEMA_VERSION,
                &wire_payload,
            ) {
                Ok(digest) => digest,
                Err(_) => continue,
            };
            let envelope = FactEnvelope {
                schema_version: 1,
                fact_id: fact_id.clone(),
                turn_id: self.turn_id(),
                run_id: self.run_id(),
                call_id: None,
                commit_seq: CommitSeq(seq),
                operation_id: OperationId::new(fact_id.as_str()),
                occurred_at: now_timestamp(),
                payload_digest: fact_digest,
                fact: payload.clone(),
            };
            let projection = match FactProjector::new().project(&envelope) {
                Ok(ProjectionOutcome::Publish(projection)) => *projection,
                _ => continue,
            };
            let payload_digest = match digest::domain_digest(
                PUBLIC_EVENT_DOMAIN,
                projection.schema_version,
                &serde_json::to_value(&projection).unwrap_or(serde_json::Value::Null),
            ) {
                Ok(digest) => digest,
                Err(_) => continue,
            };
            let event = DurableEvent {
                fact_id: fact_id.clone(),
                publish_key: format!(
                    "agent_kernel:{}:{}",
                    self.turn_id().as_str(),
                    fact_id.as_str()
                ),
                commit_seq: CommitSeq(seq),
                run_id: self.run_id(),
                turn_id: self.turn_id(),
                schema_version: 1,
                payload: projection,
                payload_digest: payload_digest.clone(),
            };
            if let Err(error) = self.kernel.events.publish_durable(event.clone()).await {
                self.kernel.record_gap(PublicationGap {
                    publish_key: event.publish_key,
                    source_fact_id: event.fact_id,
                    turn_id: event.turn_id,
                    commit_seq: event.commit_seq,
                    payload_digest,
                    reason: PublicationGapReason::PublicationRejected,
                    detected_at: now_timestamp(),
                });
                let _ = error;
            }
        }
    }

    // ---- 终态与信号 ----

    async fn finalize(&mut self, terminal: RunTerminal) -> Result<(), KernelError> {
        let steer = self.kernel.take_steer(&self.turn_id());
        let successor = steer
            .as_ref()
            .map(|command| run_id_for(&command.operation_id));
        let mut payloads = Vec::new();
        if let (Some(command), Some(successor_id)) = (&steer, &successor)
            && matches!(
                command.intent,
                agent_runtime_contracts::agent_kernel::SteerIntent::Interject
                    | agent_runtime_contracts::agent_kernel::SteerIntent::Redirect
            )
        {
            payloads.push(DurableFact::RunSuperseded {
                successor_run_id: successor_id.clone(),
            });
        }
        payloads.push(DurableFact::RunTerminal { terminal });
        match self.commit(payloads).await {
            Ok(_) => self.emit_terminal(terminal).await,
            Err(error) if error.code == KernelErrorCode::RunTerminated => {
                let view =
                    read_view(self.kernel.store.as_ref(), &self.turn_id(), &self.run_id()).await?;
                if let Some(existing) = view.terminal {
                    self.emit_terminal(existing).await;
                }
            }
            Err(error) if error.code == KernelErrorCode::StaleRun => return Ok(()),
            Err(error) => return Err(error),
        }
        if let Ok(view) =
            read_view(self.kernel.store.as_ref(), &self.turn_id(), &self.run_id()).await
        {
            let (outcome, stop_reason) = self.terminal_outcome(terminal);
            self.emit_stage(
                LoopStage::Finalized {
                    finalize_complete: true,
                    succeeded: matches!(terminal, RunTerminal::Completed),
                    stop_reason: stop_reason.clone(),
                },
                Some(self.turn_id()),
            )
            .await;
            self.lifecycle_hook(LoopLifecycleStage::BeforeLoopEnd, &view)
                .await?;
            self.emit_stage(
                LoopStage::LoopEnd {
                    outcome,
                    stop_reason,
                    turn_count: view.reply_count as usize,
                },
                None,
            )
            .await;
        }
        if let Some(command) = steer {
            let _ = self
                .kernel
                .admit_successor(&self.turn_id(), &self.lease.binding, command)
                .await;
        }
        Ok(())
    }

    async fn emit_snapshot(&self) {
        if let Ok(snapshot) = self
            .kernel
            .store
            .load(agent_runtime_contracts::agent_kernel::LoadRun {
                turn_id: self.turn_id(),
                run_id: self.run_id(),
            })
            .await
        {
            self.kernel.emit(RuntimeSignal::Snapshot(snapshot));
        }
    }

    async fn emit_terminal(&self, terminal: RunTerminal) {
        if let Ok(snapshot) = self
            .kernel
            .store
            .load(agent_runtime_contracts::agent_kernel::LoadRun {
                turn_id: self.turn_id(),
                run_id: self.run_id(),
            })
            .await
        {
            let _ = terminal;
            self.kernel.emit(RuntimeSignal::Terminal(snapshot));
        }
    }
}

/// 跨门回执对账结论。
enum ReceiptResolution {
    /// 可信结果（含证明未执行的 Cancelled）。
    Outcome(ToolOutcome),
    /// 仍在执行，保持等待。
    Pending,
    /// 无可信证据，持久化 OutcomeUnknown。
    Unknown,
}

/// 裁决分流。
enum DecisionFlow {
    Grant(Box<ExecutionGrant>),
    Outcome(ToolOutcome),
    Parked,
}

fn denied(reason: DenialReason, message: &str) -> ToolOutcome {
    ToolOutcome::Denied(DenialData {
        reason,
        message: message.to_string(),
    })
}
