//! 每 Run 唯一的 LoopDriver：按 loop_and_state.md 3.1 主 Loop 串行推进。
//!
//! 驱动持有自己的 RunLease（fence）；接管后旧驱动的写入被 RunStore 以
//! StaleRun 拒绝，旧驱动随即退出，不与新代竞争。所有历史写入都经 RunStore
//! 原子提交；执行闭包不直接写历史。

use std::collections::HashMap;
use std::sync::Arc;

use super::hooks::{
    HookSnapshot, LoopLifecycleStage, LoopOutcome, LoopStage, Phase, PhaseRecord, PhaseResult,
    StopReason,
};
use agent_core_spec::agent_kernel::{
    ApprovalResolution, AttemptId, BarrierReceipt, BarrierRequest, CallId, CancellationData,
    CommitFacts, CommitReceipt, CommitSeq, Digest, DurableFact, ExecutionGrant, ExecutionPermit,
    FactEnvelope, FactId, KernelError, KernelErrorCode, LocalOutcomeEvidence, NewFact, OperationId,
    PublicationGap, PublicationGapReason, Revision, RunId, RunTerminal, Timestamp, ToolOutcome,
    UnknownOutcomeData,
};
use agent_core_spec::agent_kernel::{
    AssembleRequest, AssembledContext, AuditSamplingDecision, BeforeSendObserver,
    BeforeSendRequest, ExecuteToolCall, ModelCapabilityQuery, ModelChunk, ModelDispatchKind,
    ModelFinish, ModelReply, ObservationAccepted, PrepareModelCall, PrepareToolCall,
    PreparedToolCall, ReceiptQueryResult, RequestAuditRecord, RunLease, RuntimeDelta,
    RuntimeSignal, ToolCatalogQuery, ToolExecutionReport, ToolReceiptQuery,
};
use agent_core_spec::{CancellationToken, TurnId};
use chrono::{SecondsFormat, Utc};
use futures_util::StreamExt;
use futures_util::future::{BoxFuture, join_all};

use super::kernel::{AgentKernel, run_id_for};
use super::view::{CallView, RunView, read_view};
use crate::digest;

/// 提交请求摘要域（排除 fence 与 expected_revision）。
const COMMIT_DOMAIN: &str = "agent_kernel.commit_request.v1";
/// 门请求摘要域。
const GATE_DOMAIN: &str = "agent_kernel.gate_request.v1";
/// 模型绑定摘要域。
const MODEL_BINDING_DOMAIN: &str = "agent_kernel.model_binding.v1";
/// 存储请求 DTO（CommitFacts/OpenExecutionGate）自带的 schema_version；
/// 请求摘要信封使用同一值（候选 1，待契约冻结）。
const REQUEST_SCHEMA_VERSION: u32 = 1;
/// 写冲突重试上限（有界）。
const MAX_WRITE_RETRIES: u32 = 64;

/// 当前 UTC 时间戳（候选 RFC 3339 毫秒约定）。
fn now_timestamp() -> Timestamp {
    Timestamp(Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true))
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

/// 内核内部 before_send 观测器：请求审计＋摘要受理。
struct KernelObserver {
    events: Arc<dyn agent_core_spec::agent_kernel::EventSink>,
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
        self.kernel.mark_inactive(&run_id, self.lease.fencing_token);
    }

    fn hook_snapshot(&self, view: &RunView) -> HookSnapshot {
        HookSnapshot {
            turn_id: self.turn_id(),
            run_id: self.run_id(),
            facts: view.facts.clone(),
            phases: self.phase_records.clone(),
            stop_reason: self.pending_stop.clone(),
            reply_count: view.reply_count,
            tool_call_count: view.calls.len(),
        }
    }

    fn adopt_decision(&mut self, decision: super::HookDecision) {
        if let Some(input) = decision.input {
            self.input = input;
        }
        if let Some(stop) = decision.stop {
            self.pending_stop = Some(stop);
            self.cancel.cancel();
        }
    }

    async fn lifecycle_hook(
        &mut self,
        stage: LoopLifecycleStage,
        view: &RunView,
    ) -> Result<(), KernelError> {
        match self
            .kernel
            .hooks
            .lifecycle(stage, self.hook_snapshot(view))
            .await
        {
            Ok(decision) => self.adopt_decision(decision),
            Err(_)
                if matches!(
                    stage,
                    LoopLifecycleStage::BeforeLoopStart
                        | LoopLifecycleStage::BeforeTurnStart
                        | LoopLifecycleStage::AfterTurnEnd
                ) =>
            {
                self.hook_failed = true;
                self.cancel.cancel();
            }
            Err(_) => {}
        }
        Ok(())
    }

    async fn phase_hook(
        &mut self,
        phase: Phase,
        result: Option<PhaseResult>,
        view: &RunView,
    ) -> Result<(), KernelError> {
        if result != Some(PhaseResult::NotExecuted) {
            match self
                .kernel
                .hooks
                .phase(phase, result, self.hook_snapshot(view))
                .await
            {
                Ok(decision) => self.adopt_decision(decision),
                Err(_) => {
                    self.hook_failed = true;
                    self.cancel.cancel();
                }
            }
        }
        self.emit_stage(
            if let Some(result) = result {
                LoopStage::After {
                    phase,
                    result,
                    skipped: None,
                    error: None,
                    tool_call_count: (phase == Phase::ModelRequest)
                        .then_some(view.reply_intents.len()),
                }
            } else {
                LoopStage::Before(phase)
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
        self.kernel
            .hooks
            .stage(stage, self.turn_id(), self.run_id(), turn_id.is_some())
            .await;
    }

    async fn continuation(&mut self, view: &RunView) -> Result<Option<String>, KernelError> {
        self.kernel
            .hooks
            .continuation(self.hook_snapshot(view))
            .await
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
            agent_core_spec::agent_kernel::SteerIntent::Interject => Some(RunTerminal::Completed),
            agent_core_spec::agent_kernel::SteerIntent::Redirect => Some(RunTerminal::Cancelled),
            agent_core_spec::agent_kernel::SteerIntent::AfterTurn => None,
        }
    }

    // ---- 装配与屏障 ----

    async fn load_revision(&self) -> Result<u64, KernelError> {
        let snapshot = self
            .kernel
            .store
            .load(agent_core_spec::agent_kernel::LoadRun {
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
            // Never execute truncated tool arguments or report a rejected generation as success.
            if matches!(reply.finish, ModelFinish::Error | ModelFinish::Length)
                || (reply.finish == ModelFinish::ToolCalls && reply.tool_calls.is_empty())
                || reply.attempt_id != attempt_id
                || reply.model_request_id != model_request_id
            {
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
        let mut ready = Vec::new();
        let mut immediate: Vec<(
            CallId,
            ToolOutcome,
            Option<agent_core_spec::agent_kernel::PermitId>,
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
            let preparation = match self.prepared_for(call, &view.reply_intents).await? {
                Some(prepared) => prepared,
                None => return Ok(BatchOutcome::Parked),
            };
            // 裁决（审批分流）。
            let grant = match self.decide_or_approve(call, &preparation).await? {
                DecisionFlow::Grant(grant) => grant,
                DecisionFlow::Outcome(outcome) => {
                    immediate.push((call.call_id.clone(), outcome, None));
                    continue;
                }
                DecisionFlow::Parked => return Ok(BatchOutcome::Parked),
            };
            ready.push((preparation.prepared, grant));
        }
        // A later call can park the entire batch. Never consume a permit
        // until every call has passed the preparation and approval phase.
        let mut executions = Vec::with_capacity(ready.len());
        for (prepared, grant) in ready {
            // 门前取消：裁决期间到达的取消使调用以 Cancelled 收尾，不开门、不执行。
            if self.cancel.is_cancelled() {
                immediate.push((
                    prepared.call_id.clone(),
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

    async fn prepared_for(
        &mut self,
        call: &CallView,
        intents: &[agent_core_spec::agent_kernel::ToolCallIntent],
    ) -> Result<Option<agent_core_spec::agent_kernel::ToolPreparation>, KernelError> {
        let intent = intents
            .iter()
            .find(|intent| intent.call_id == call.call_id)
            .ok_or_else(|| {
                KernelError::new(
                    KernelErrorCode::InvalidInput,
                    "persisted tool intent is absent",
                )
            })?;
        let request = PrepareToolCall {
            turn_id: self.turn_id(),
            run_id: self.run_id(),
            call_id: call.call_id.clone(),
            tool_name: intent.tool_name.clone(),
            arguments: intent.arguments.clone(),
            tool_catalog_digest: self.lease.binding.tool_catalog_digest.clone(),
        };
        // A settled human answer is durable evidence even when reconstruction of
        // the host execution token fails after a restart. Record that answer
        // before rebuilding a token; no permit is issued until reconstruction.
        if call.approval.is_some() {
            let data = call.prepared.as_ref().ok_or_else(|| {
                KernelError::new(
                    KernelErrorCode::InvalidInput,
                    "approval has no committed preparation",
                )
            })?;
            let descriptor = match self.rebuild_prepared(call, data).await {
                Ok(descriptor) => descriptor,
                Err(error) => return self.defer_preparation(call, error.code).await,
            };
            let mut result = self
                .authorize_prepared(call, request.clone(), descriptor)
                .await?;
            if matches!(
                result.decision,
                agent_core_spec::agent_kernel::ToolGateDecision::Ready(_)
            ) {
                let prepared = match self.kernel.tools.prepare(request).await {
                    Ok(prepared) => prepared,
                    Err(error) => return self.defer_preparation(call, error.code).await,
                };
                if !same_preparation(result.prepared, &prepared) {
                    return self
                        .defer_preparation(call, KernelErrorCode::BindingChanged)
                        .await;
                }
                result.prepared = prepared;
            }
            return Ok(Some(result));
        }
        let prepared = match self.kernel.tools.prepare(request.clone()).await {
            Ok(prepared) => prepared,
            Err(error) if call.prepared.is_some() => {
                return self.defer_preparation(call, error.code).await;
            }
            Err(error) => return Err(error),
        };
        if prepared.run_id != self.run_id()
            || prepared.turn_id != self.turn_id()
            || prepared.call_id != call.call_id
            || prepared.tool_name != intent.tool_name
        {
            if call.prepared.is_some() {
                return self
                    .defer_preparation(call, KernelErrorCode::BindingChanged)
                    .await;
            }
            return Err(KernelError::new(
                KernelErrorCode::BindingChanged,
                "tool preparation identity changed",
            ));
        }
        if let Some(data) = &call.prepared {
            let restored = match self.rebuild_prepared(call, data).await {
                Ok(restored) => restored,
                Err(error) => return self.defer_preparation(call, error.code).await,
            };
            if !same_preparation(restored, &prepared) {
                return self
                    .defer_preparation(call, KernelErrorCode::BindingChanged)
                    .await;
            }
        } else {
            self.commit(vec![DurableFact::CallPrepared {
                call_id: prepared.call_id.clone(),
                tool_name: prepared.tool_name.clone(),
                final_args: prepared.final_args.clone(),
                args_digest: prepared.args_digest.clone(),
                tool_binding_digest: prepared.tool_binding_digest.clone(),
            }])
            .await?;
        }
        self.authorize_prepared(call, request, prepared)
            .await
            .map(Some)
    }

    async fn defer_preparation(
        &mut self,
        call: &CallView,
        reason: KernelErrorCode,
    ) -> Result<Option<agent_core_spec::agent_kernel::ToolPreparation>, KernelError> {
        self.commit(vec![DurableFact::PreparationDeferred {
            call_id: call.call_id.clone(),
            reason,
        }])
        .await?;
        self.kernel.mark_parked(&self.run_id());
        self.emit_snapshot().await;
        Ok(None)
    }

    async fn authorize_prepared(
        &mut self,
        call: &CallView,
        request: PrepareToolCall,
        prepared: PreparedToolCall,
    ) -> Result<agent_core_spec::agent_kernel::ToolPreparation, KernelError> {
        let result = self
            .kernel
            .tools
            .prepare_and_gate(agent_core_spec::agent_kernel::GateToolCall {
                request,
                binding: self.lease.binding.clone(),
                restored: Some(prepared.clone()),
                approval: call.approval.clone(),
                approval_resolution: call.approval_resolution.clone(),
            })
            .await?;
        if result.prepared != prepared {
            return Err(KernelError::new(
                KernelErrorCode::BindingChanged,
                "authorization changed the committed preparation",
            ));
        }
        if let Some(resolution) = &result.approval_resolution {
            let approval = call.approval.as_ref().ok_or_else(|| {
                KernelError::new(
                    KernelErrorCode::InvalidInput,
                    "resolution has no committed approval",
                )
            })?;
            if !matches!(resolution, ApprovalResolution::Pending)
                && call.approval_resolution.as_ref() != Some(resolution)
            {
                self.commit(vec![DurableFact::ApprovalResolved {
                    approval_id: approval.approval_id.clone(),
                    resolution: resolution.clone(),
                }])
                .await?;
            }
        }
        Ok(result)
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

    async fn decide_or_approve(
        &mut self,
        call: &CallView,
        preparation: &agent_core_spec::agent_kernel::ToolPreparation,
    ) -> Result<DecisionFlow, KernelError> {
        use agent_core_spec::agent_kernel::ToolGateDecision;
        match &preparation.decision {
            ToolGateDecision::Ready(grant) => Ok(DecisionFlow::Grant(Box::new(grant.clone()))),
            ToolGateDecision::Denied(data) => {
                Ok(DecisionFlow::Outcome(ToolOutcome::Denied(data.clone())))
            }
            ToolGateDecision::Aborted(data) => {
                Ok(DecisionFlow::Outcome(ToolOutcome::Cancelled(data.clone())))
            }
            ToolGateDecision::WaitingExternal(approval) => {
                if call.approval.as_ref().is_some_and(|old| old != approval) {
                    return Err(KernelError::new(
                        KernelErrorCode::BindingChanged,
                        "pending approval identity changed",
                    ));
                }
                if call.approval.is_none() {
                    self.commit(vec![
                        DurableFact::ApprovalPending {
                            approval: approval.clone(),
                        },
                        DurableFact::WaitingExternal {
                            approval_id: approval.approval_id.clone(),
                        },
                    ])
                    .await?;
                }
                self.kernel.mark_parked(&self.run_id());
                self.emit_snapshot().await;
                Ok(DecisionFlow::Parked)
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
            let request = agent_core_spec::agent_kernel::OpenExecutionGate {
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
                Ok(permit) => {
                    // The store commits this fact inside the gate transaction,
                    // outside the regular commit/publish path.
                    if let Ok(page) = self
                        .kernel
                        .store
                        .history(agent_core_spec::agent_kernel::HistoryQuery {
                            turn_id: self.turn_id(),
                            run_id: Some(self.run_id()),
                            after_commit_seq: Some(CommitSeq(
                                permit.gate_commit_seq.0.saturating_sub(1),
                            )),
                            limit: 1,
                        })
                        .await
                        && let Some(fact) = page.facts.into_iter().next()
                        && matches!(&fact.fact, DurableFact::ExecutionPermitted { permit: stored } if stored == &permit)
                    {
                        self.publish_fact(fact).await;
                    }
                    return Ok(permit);
                }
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
                == agent_core_spec::agent_kernel::ToolExecutionMode::Concurrent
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
        permit_id: Option<agent_core_spec::agent_kernel::PermitId>,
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
            let fact_id = match payload {
                DurableFact::ModelResponseCommitted { attempt_id, .. } => {
                    super::model_response_id(attempt_id)
                }
                _ => FactId::new(format!(
                    "f-{}-{}-{}-{}",
                    self.run_id().as_str(),
                    self.lease.fencing_token.0,
                    self.seq,
                    index
                )),
            };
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
                    self.publish(&receipt, &operation_id, &facts).await;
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
    async fn publish(
        &self,
        receipt: &CommitReceipt,
        operation_id: &OperationId,
        facts: &[NewFact],
    ) {
        for (index, fact) in facts.iter().enumerate() {
            let Some(fact_id) = receipt.fact_ids.get(index) else {
                continue;
            };
            let Some(offset) = u64::try_from(index).ok() else {
                continue;
            };
            let Some(seq) = receipt.first_commit_seq.0.checked_add(offset) else {
                continue;
            };
            let envelope = FactEnvelope {
                schema_version: 1,
                fact_id: fact_id.clone(),
                turn_id: self.turn_id(),
                run_id: self.run_id(),
                call_id: None,
                commit_seq: CommitSeq(seq),
                operation_id: operation_id.clone(),
                occurred_at: fact.occurred_at.clone(),
                payload_digest: fact.payload_digest.clone(),
                fact: fact.payload.clone(),
            };
            self.publish_fact(envelope).await;
        }
    }

    async fn publish_fact(&self, envelope: FactEnvelope) {
        if self.kernel.events.durable(envelope.clone()).await.is_err() {
            let fact_id = &envelope.fact_id;
            self.kernel.record_gap(PublicationGap {
                publish_key: format!("agent_kernel:{}:{}", self.turn_id(), fact_id),
                source_fact_id: fact_id.clone(),
                turn_id: self.turn_id(),
                commit_seq: envelope.commit_seq,
                payload_digest: envelope.payload_digest,
                reason: PublicationGapReason::PublicationRejected,
                detected_at: now_timestamp(),
            });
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
                agent_core_spec::agent_kernel::SteerIntent::Interject
                    | agent_core_spec::agent_kernel::SteerIntent::Redirect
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
            .load(agent_core_spec::agent_kernel::LoadRun {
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
            .load(agent_core_spec::agent_kernel::LoadRun {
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

// CallPrepared persists the frozen inputs, not the per-call scheduling mode.
// Recompute scheduling from the live token exactly as on the first prepare.
fn same_preparation(mut restored: PreparedToolCall, live: &PreparedToolCall) -> bool {
    restored.execution_mode = live.execution_mode;
    &restored == live
}
