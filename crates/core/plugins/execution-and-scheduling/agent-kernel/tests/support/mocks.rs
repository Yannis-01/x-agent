//! 脚本化 mock 端口：模型／工具／权限，供黄金与故障测试驱动内核。
//!
//! 这些是验证设施，不进入生产依赖图。副作用计数器独立于 RunStore。
#![allow(unused_imports, dead_code)]

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use agent_runtime_contracts::agent_kernel::{
    AuditBodySampling, AuditPolicy, BeforeSendObserver, BeforeSendRequest, ContinuationCapability,
    DeltaKind, EncodedRequestView, EphemeralDelta, ExecuteToolCall, ExecutionGrantMirrorWriter,
    GrantMirrorWrite, IdempotencyCapability, ModelCallDescriptor, ModelCapabilities,
    ModelCapabilityQuery, ModelChunk, ModelFinish, ModelPort, ModelReply, ObservationAccepted,
    PolicyDecision, PolicyDecisionRequest, PolicyService, PrepareModelCall, PrepareToolCall,
    PreparedModelCall, PreparedToolCall, PublicDeltaProjection, ReceiptCapability,
    ReceiptQueryResult, ResolveApproval, RetrySafety, ToolCatalogQuery, ToolCatalogSnapshot,
    ToolDefinitionView, ToolExecutionMode, ToolExecutionReport, ToolPort, ToolReceipt,
    ToolReceiptQuery,
};
use chrono::{SecondsFormat, Utc};
use codeagent_plugin_agent_kernel::digest;
use core_contracts::agent_kernel::{
    ApprovalRef, ApprovalResolution, AttemptId, CallId, CancellationData, DenialData, DenialFact,
    DenialReason, Digest, ExecutionGrant, GrantKind, KernelError, KernelErrorCode, ModelBlock,
    OperationId, PermitId, RunId, SegmentId, Timestamp, ToolFailureData, ToolOutcome,
    ToolResultData, UnknownOutcomeData, UsageSnapshot,
};
use core_contracts::{ApprovalId, CancellationToken, TurnId};
use futures_util::future::BoxFuture;
use futures_util::stream::BoxStream;
use tokio::sync::watch;

fn now() -> Timestamp {
    Timestamp(Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true))
}

fn md(domain: &str, value: &serde_json::Value) -> Digest {
    // 测试设施：mock 投影均无 DTO schema_version，用候选默认 1（待冻结）。
    digest::domain_digest(domain, digest::CANDIDATE_SCHEMA_VERSION, value).unwrap()
}

/// 确定性等待闸：watch 保留状态，避免 Notify 丢唤醒。
pub struct Gate {
    entered: watch::Sender<bool>,
    release: watch::Sender<bool>,
}

impl Gate {
    pub fn new() -> Arc<Self> {
        let (entered, _) = watch::channel(false);
        let (release, _) = watch::channel(false);
        Arc::new(Self { entered, release })
    }
    /// 工具/权限侧：标记进入并等待释放。
    pub async fn pass(&self) {
        self.entered.send_replace(true);
        let mut rx = self.release.subscribe();
        let _ = rx.wait_for(|v| *v).await;
    }
    /// 测试侧：等待进入。
    pub async fn wait_entered(&self) {
        let mut rx = self.entered.subscribe();
        let _ = rx.wait_for(|v| *v).await;
    }
    /// 测试侧：释放。
    pub fn release(&self) {
        self.release.send_replace(true);
    }
}

/// 并发汇合闸：target 个执行都进入后才一起返回。
pub struct Rendezvous {
    target: usize,
    arrived: watch::Sender<usize>,
}

impl Rendezvous {
    pub fn new(target: usize) -> Arc<Self> {
        let (arrived, _) = watch::channel(0usize);
        Arc::new(Self { target, arrived })
    }
    pub async fn arrive_and_wait(&self) {
        self.arrived.send_modify(|count| *count += 1);
        let mut rx = self.arrived.subscribe();
        let _ = rx.wait_for(|count| *count >= self.target).await;
    }
}

// ---- MockModelPort ----

#[derive(Clone)]
pub struct ModelStep {
    pub deltas: Vec<String>,
    pub content: Vec<ModelBlock>,
    pub tool_calls: Vec<agent_runtime_contracts::agent_kernel::ToolCallIntent>,
    pub usage: UsageSnapshot,
    pub finish: ModelFinish,
    pub error: Option<KernelErrorCode>,
}

impl ModelStep {
    pub fn text(text: &str) -> Self {
        Self {
            deltas: Vec::new(),
            content: vec![ModelBlock::Text(text.to_string())],
            tool_calls: Vec::new(),
            usage: UsageSnapshot {
                input_tokens: 10,
                output_tokens: 5,
                total_tokens: 15,
            },
            finish: ModelFinish::Stop,
            error: None,
        }
    }
    pub fn with_tools(
        mut self,
        calls: Vec<agent_runtime_contracts::agent_kernel::ToolCallIntent>,
    ) -> Self {
        self.tool_calls = calls;
        self.finish = ModelFinish::ToolCalls;
        self
    }
}

pub struct SendRecord {
    pub attempt_id: AttemptId,
    pub model_request_id: String,
}

struct ModelInner {
    steps: Mutex<VecDeque<ModelStep>>,
    sends: Mutex<Vec<SendRecord>>,
    caps: ModelCapabilities,
}

pub struct MockModelPort {
    inner: Arc<ModelInner>,
}

impl MockModelPort {
    pub fn new(steps: Vec<ModelStep>) -> Self {
        Self {
            inner: Arc::new(ModelInner {
                steps: Mutex::new(steps.into()),
                sends: Mutex::new(Vec::new()),
                caps: ModelCapabilities {
                    context_window: 8192,
                    max_input_tokens: None,
                    max_output_tokens: None,
                    continuation: ContinuationCapability::Unsupported,
                    retry_safety: RetrySafety::BeforeExposureOnly,
                },
            }),
        }
    }
    pub fn text(text: &str) -> Self {
        Self::new(vec![ModelStep::text(text)])
    }
    pub fn send_count(&self) -> usize {
        self.inner.sends.lock().unwrap().len()
    }
}

struct MockPrepared {
    inner: Arc<ModelInner>,
    run_id: RunId,
    descriptor: ModelCallDescriptor,
    step: ModelStep,
    observer: Arc<dyn BeforeSendObserver>,
    encoded: EncodedRequestView,
    dispatched: AtomicBool,
}

impl MockPrepared {
    fn record_send(&self) {
        self.inner.sends.lock().unwrap().push(SendRecord {
            attempt_id: self.descriptor.attempt_id.clone(),
            model_request_id: self.descriptor.model_request_id.clone(),
        });
    }
    async fn observe(&self) -> Result<(), KernelError> {
        let request = BeforeSendRequest {
            descriptor: self.descriptor.clone(),
            encoded_request: self.encoded.clone(),
            request_digest: self.descriptor.request_digest.clone(),
            audit: AuditPolicy {
                body_sampling: AuditBodySampling::Disabled,
            },
        };
        self.observer.before_send(request).await?;
        Ok(())
    }
    fn reply(&self) -> ModelReply {
        ModelReply {
            model_request_id: self.descriptor.model_request_id.clone(),
            attempt_id: self.descriptor.attempt_id.clone(),
            content: self.step.content.clone(),
            tool_calls: self.step.tool_calls.clone(),
            usage: self.step.usage,
            finish: self.step.finish,
            continuation: None,
        }
    }
}

impl ModelPort for MockModelPort {
    fn capabilities<'a>(
        &'a self,
        _query: ModelCapabilityQuery,
    ) -> BoxFuture<'a, Result<ModelCapabilities, KernelError>> {
        let caps = self.inner.caps.clone();
        Box::pin(async move { Ok(caps) })
    }
    fn prepare<'a>(
        &'a self,
        request: PrepareModelCall,
        observer: Arc<dyn BeforeSendObserver>,
    ) -> BoxFuture<'a, Result<Arc<dyn PreparedModelCall>, KernelError>> {
        let inner = self.inner.clone();
        Box::pin(async move {
            let step = inner.steps.lock().unwrap().pop_front().ok_or_else(|| {
                KernelError::new(KernelErrorCode::Internal, "no scripted model step")
            })?;
            let body = serde_json::json!({ "messages": request.context.messages, "model": request.binding });
            let request_digest = md("agent_kernel.model_request.v1", &body);
            let descriptor = ModelCallDescriptor {
                model_request_id: request.model_request_id,
                attempt_id: request.attempt_id,
                request_digest,
                binding_digest: request.binding_digest,
                continuation: None,
            };
            let encoded = EncodedRequestView {
                content_type: "application/json".to_string(),
                body,
            };
            Ok(Arc::new(MockPrepared {
                inner,
                run_id: request.run_id,
                descriptor,
                step,
                observer,
                encoded,
                dispatched: AtomicBool::new(false),
            }) as Arc<dyn PreparedModelCall>)
        })
    }
}

impl PreparedModelCall for MockPrepared {
    fn descriptor(&self) -> ModelCallDescriptor {
        self.descriptor.clone()
    }
    fn stream<'a>(
        &'a self,
        cancel: CancellationToken,
    ) -> BoxStream<'a, Result<ModelChunk, KernelError>> {
        if self.dispatched.swap(true, Ordering::SeqCst) {
            return Box::pin(futures_util::stream::once(async {
                Err(KernelError::new(
                    KernelErrorCode::CallAlreadyDispatched,
                    "already dispatched",
                ))
            }));
        }
        self.record_send();
        let state = StreamState {
            prepared: self,
            cancel,
            observed: false,
            idx: 0,
            done: false,
        };
        Box::pin(futures_util::stream::unfold(state, |mut s| async move {
            if s.done {
                return None;
            }
            if !s.observed {
                s.observed = true;
                if let Err(error) = s.prepared.observe().await {
                    s.done = true;
                    return Some((Err(error), s));
                }
            }
            if s.cancel.is_cancelled() {
                s.done = true;
                return Some((
                    Err(KernelError::new(
                        KernelErrorCode::Cancelled,
                        "model cancelled",
                    )),
                    s,
                ));
            }
            let step = &s.prepared.step;
            if let Some(text) = step.deltas.get(s.idx).cloned() {
                s.idx += 1;
                let delta = EphemeralDelta {
                    run_id: s.prepared.run_id.clone(),
                    attempt_id: s.prepared.descriptor.attempt_id.clone(),
                    segment_id: SegmentId::new("seg-1"),
                    segment_seq: s.idx as u64,
                    kind: DeltaKind::Text,
                    payload: PublicDeltaProjection {
                        content: serde_json::json!(text),
                    },
                };
                return Some((Ok(ModelChunk::Delta(delta)), s));
            }
            s.done = true;
            if let Some(code) = step.error {
                return Some((Err(KernelError::new(code, "scripted model error")), s));
            }
            Some((Ok(ModelChunk::Finish(s.prepared.reply())), s))
        }))
    }
    fn complete<'a>(
        &'a self,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<ModelReply, KernelError>> {
        Box::pin(async move {
            if self.dispatched.swap(true, Ordering::SeqCst) {
                return Err(KernelError::new(
                    KernelErrorCode::CallAlreadyDispatched,
                    "already dispatched",
                ));
            }
            self.record_send();
            self.observe().await?;
            if cancel.is_cancelled() {
                return Err(KernelError::new(
                    KernelErrorCode::Cancelled,
                    "model cancelled",
                ));
            }
            if let Some(code) = self.step.error {
                return Err(KernelError::new(code, "scripted model error"));
            }
            Ok(self.reply())
        })
    }
}

struct StreamState<'a> {
    prepared: &'a MockPrepared,
    cancel: CancellationToken,
    observed: bool,
    idx: usize,
    done: bool,
}

// ---- MockToolPort ----

#[derive(Clone)]
pub enum ToolScript {
    Success(serde_json::Value),
    Failure(String),
    NoReceipt,
}

pub struct MockToolPort {
    pub preparation_available: AtomicBool,
    pub tools: Vec<ToolDefinitionView>,
    pub catalog_digest: Digest,
    scripts: Mutex<HashMap<CallId, ToolScript>>,
    default: ToolScript,
    pub execute_entries: Mutex<Vec<(CallId, PermitId)>>,
    pub effects: AtomicU64,
    pub duplicate_attempts: AtomicU64,
    pub unauthorized: AtomicU64,
    accepted: Mutex<HashSet<PermitId>>,
    receipts: Mutex<HashMap<CallId, ReceiptQueryResult>>,
    gates: Mutex<HashMap<CallId, Arc<Gate>>>,
    rendezvous: Mutex<Option<Arc<Rendezvous>>>,
}

impl MockToolPort {
    pub fn new(tools: Vec<ToolDefinitionView>, catalog_digest: Digest) -> Self {
        Self {
            preparation_available: AtomicBool::new(true),
            tools,
            catalog_digest,
            scripts: Mutex::new(HashMap::new()),
            default: ToolScript::Success(serde_json::json!({"ok": true})),
            execute_entries: Mutex::new(Vec::new()),
            effects: AtomicU64::new(0),
            duplicate_attempts: AtomicU64::new(0),
            unauthorized: AtomicU64::new(0),
            accepted: Mutex::new(HashSet::new()),
            receipts: Mutex::new(HashMap::new()),
            gates: Mutex::new(HashMap::new()),
            rendezvous: Mutex::new(None),
        }
    }
    pub fn set_script(&self, call: &str, script: ToolScript) {
        self.scripts
            .lock()
            .unwrap()
            .insert(CallId::new(call), script);
    }
    pub fn set_receipt(&self, call: &str, result: ReceiptQueryResult) {
        self.receipts
            .lock()
            .unwrap()
            .insert(CallId::new(call), result);
    }
    pub fn set_gate(&self, call: &str, gate: Arc<Gate>) {
        self.gates.lock().unwrap().insert(CallId::new(call), gate);
    }
    pub fn set_rendezvous(&self, rendezvous: Arc<Rendezvous>) {
        *self.rendezvous.lock().unwrap() = Some(rendezvous);
    }
    pub fn effect_count(&self) -> u64 {
        self.effects.load(Ordering::SeqCst)
    }
    pub fn entry_count(&self) -> usize {
        self.execute_entries.lock().unwrap().len()
    }
    fn script_for(&self, call: &CallId) -> ToolScript {
        self.scripts
            .lock()
            .unwrap()
            .get(call)
            .cloned()
            .unwrap_or_else(|| self.default.clone())
    }
}

pub fn tool_def(name: &str, mode: ToolExecutionMode) -> ToolDefinitionView {
    ToolDefinitionView {
        tool_name: name.to_string(),
        description: format!("mock tool {name}"),
        input_schema: serde_json::json!({"type": "object"}),
        execution_mode: mode,
        idempotency: Some(IdempotencyCapability {
            key_required: false,
        }),
        receipt_query: Some(ReceiptCapability { queryable: true }),
    }
}

impl ToolPort for MockToolPort {
    fn catalog<'a>(
        &'a self,
        query: ToolCatalogQuery,
    ) -> BoxFuture<'a, Result<ToolCatalogSnapshot, KernelError>> {
        let snapshot = ToolCatalogSnapshot {
            run_id: query.run_id,
            catalog_digest: self.catalog_digest.clone(),
            tools: self.tools.clone(),
        };
        Box::pin(async move { Ok(snapshot) })
    }
    fn prepare_and_gate<'a>(
        &'a self,
        request: PrepareToolCall,
    ) -> BoxFuture<'a, Result<PreparedToolCall, KernelError>> {
        Box::pin(async move {
            if !self.preparation_available.load(Ordering::SeqCst) {
                return Err(KernelError::new(
                    KernelErrorCode::NotReady,
                    "host preparation is unavailable",
                ));
            }
            let definition = self
                .tools
                .iter()
                .find(|tool| tool.tool_name == request.tool_name)
                .ok_or_else(|| {
                    KernelError::new(KernelErrorCode::BindingChanged, "tool absent from catalog")
                })?;
            let final_args = request.arguments.clone();
            let args_digest = md("agent_kernel.tool_args.v1", &final_args);
            let tool_binding_digest = md(
                "agent_kernel.tool_binding.v1",
                &serde_json::json!({
                    "tool_name": request.tool_name, "catalog_digest": request.tool_catalog_digest,
                }),
            );
            Ok(PreparedToolCall {
                run_id: request.run_id,
                turn_id: request.turn_id,
                call_id: request.call_id,
                tool_name: request.tool_name,
                final_args,
                args_digest,
                tool_binding_digest,
                execution_mode: definition.execution_mode,
                idempotency: definition.idempotency,
                receipt_query: definition.receipt_query,
            })
        })
    }
    fn commit_and_execute<'a>(
        &'a self,
        request: ExecuteToolCall,
    ) -> BoxFuture<'a, Result<ToolExecutionReport, KernelError>> {
        Box::pin(async move {
            let prepared = &request.prepared;
            let permit = &request.permit;
            if permit.call_id != prepared.call_id
                || permit.run_id != prepared.run_id
                || permit.turn_id != prepared.turn_id
                || permit.args_digest != prepared.args_digest
                || permit.tool_binding_digest != prepared.tool_binding_digest
            {
                self.unauthorized.fetch_add(1, Ordering::SeqCst);
                return Err(KernelError::new(
                    KernelErrorCode::PermitInvalid,
                    "permit does not match the prepared call",
                ));
            }
            if !self
                .accepted
                .lock()
                .unwrap()
                .insert(permit.permit_id.clone())
            {
                self.duplicate_attempts.fetch_add(1, Ordering::SeqCst);
                return Err(KernelError::new(
                    KernelErrorCode::PermitConsumed,
                    "permit already accepted",
                ));
            }
            self.execute_entries
                .lock()
                .unwrap()
                .push((prepared.call_id.clone(), permit.permit_id.clone()));
            let gate = self.gates.lock().unwrap().get(&prepared.call_id).cloned();
            if let Some(gate) = gate {
                gate.pass().await;
            }
            let rendezvous = self.rendezvous.lock().unwrap().clone();
            if let Some(rendezvous) = rendezvous {
                rendezvous.arrive_and_wait().await;
            }
            if request.cancellation.is_cancelled() {
                return Err(KernelError::new(
                    KernelErrorCode::Cancelled,
                    "tool cancelled before effect",
                ));
            }
            let receipt_id = format!("receipt-{}", prepared.call_id.as_str());
            let outcome = match self.script_for(&prepared.call_id) {
                ToolScript::Success(content) => {
                    self.effects.fetch_add(1, Ordering::SeqCst);
                    ToolOutcome::Succeeded(ToolResultData { content })
                }
                ToolScript::Failure(message) => {
                    self.effects.fetch_add(1, Ordering::SeqCst);
                    ToolOutcome::Failed(ToolFailureData {
                        error_kind: "tool-error".to_string(),
                        message,
                    })
                }
                ToolScript::NoReceipt => {
                    self.effects.fetch_add(1, Ordering::SeqCst);
                    return Err(KernelError::new(
                        KernelErrorCode::ReceiptUnavailable,
                        "effect committed without a receipt",
                    ));
                }
            };
            let receipt_digest = md(
                "agent_kernel.tool_receipt.v1",
                &serde_json::json!({
                    "call_id": prepared.call_id, "permit_id": permit.permit_id, "receipt_id": receipt_id, "outcome": outcome,
                }),
            );
            Ok(ToolExecutionReport {
                receipt: ToolReceipt {
                    call_id: prepared.call_id.clone(),
                    permit_id: permit.permit_id.clone(),
                    receipt_id,
                    outcome,
                    receipt_digest,
                },
            })
        })
    }
    fn query_receipt<'a>(
        &'a self,
        query: ToolReceiptQuery,
    ) -> BoxFuture<'a, Result<ReceiptQueryResult, KernelError>> {
        let result = self
            .receipts
            .lock()
            .unwrap()
            .get(&query.call_id)
            .cloned()
            .unwrap_or(ReceiptQueryResult::Unknown);
        Box::pin(async move { Ok(result) })
    }
}

// ---- MockPolicyService ----

#[derive(Clone, Copy)]
pub enum PolicyScript {
    Allow,
    Deny,
    NeedApproval,
}

#[derive(Clone, Copy)]
pub enum ApprovalAnswer {
    Approve,
    Deny,
    Expired,
    Revoked,
    Cancelled,
}

pub struct MockPolicyService {
    writer: Arc<dyn ExecutionGrantMirrorWriter>,
    scripts: Mutex<HashMap<CallId, PolicyScript>>,
    default: PolicyScript,
    pending: Mutex<HashMap<ApprovalId, PolicyDecisionRequest>>,
    answers: Mutex<HashMap<ApprovalId, ApprovalAnswer>>,
    gates: Mutex<HashMap<CallId, Arc<Gate>>>,
    pub decide_calls: Mutex<Vec<CallId>>,
}

impl MockPolicyService {
    pub fn new(writer: Arc<dyn ExecutionGrantMirrorWriter>, default: PolicyScript) -> Self {
        Self {
            writer,
            scripts: Mutex::new(HashMap::new()),
            default,
            pending: Mutex::new(HashMap::new()),
            answers: Mutex::new(HashMap::new()),
            gates: Mutex::new(HashMap::new()),
            decide_calls: Mutex::new(Vec::new()),
        }
    }
    pub fn set_script(&self, call: &str, script: PolicyScript) {
        self.scripts
            .lock()
            .unwrap()
            .insert(CallId::new(call), script);
    }
    pub fn set_gate(&self, call: &str, gate: Arc<Gate>) {
        self.gates.lock().unwrap().insert(CallId::new(call), gate);
    }
    pub fn deliver_approval(&self, approval: &str, answer: ApprovalAnswer) {
        self.answers
            .lock()
            .unwrap()
            .insert(ApprovalId::new(approval), answer);
    }
    fn script_for(&self, call: &CallId) -> PolicyScript {
        *self
            .scripts
            .lock()
            .unwrap()
            .get(call)
            .unwrap_or(&self.default)
    }
    fn grant_for(&self, request: &PolicyDecisionRequest, grant_id: GrantIdLocal) -> ExecutionGrant {
        ExecutionGrant {
            schema_version: 1,
            grant_id: grant_id.0,
            turn_id: request.turn_id.clone(),
            run_id: request.run_id.clone(),
            call_id: request.call_id.clone(),
            subject_digest: request.subject_digest.clone(),
            args_digest: request.args_digest.clone(),
            tool_binding_digest: request.tool_binding_digest.clone(),
            policy_generation: request.policy_generation,
            permission_boundary_digest: request.permission_boundary_digest.clone(),
            kind: GrantKind::Once,
            issued_at: now(),
            expires_at: None,
        }
    }
    async fn mirror(
        &self,
        request: &PolicyDecisionRequest,
        decision: PolicyDecision,
        op: &str,
    ) -> Result<(), KernelError> {
        let request_digest = md(
            "agent_kernel.grant_mirror_write.v1",
            &serde_json::json!({
                "request": request, "decision": decision, "operation_id": op,
            }),
        );
        self.writer
            .apply(GrantMirrorWrite {
                decision_request: request.clone(),
                decision,
                operation_id: OperationId::new(op),
                request_digest,
            })
            .await
            .map_err(|_| {
                KernelError::new(
                    KernelErrorCode::PolicyUnavailable,
                    "grant mirror unavailable",
                )
            })?;
        Ok(())
    }
}

struct GrantIdLocal(core_contracts::agent_kernel::GrantId);

impl PolicyService for MockPolicyService {
    fn decide<'a>(
        &'a self,
        request: PolicyDecisionRequest,
    ) -> BoxFuture<'a, Result<PolicyDecision, KernelError>> {
        Box::pin(async move {
            self.decide_calls
                .lock()
                .unwrap()
                .push(request.call_id.clone());
            let gate = self.gates.lock().unwrap().get(&request.call_id).cloned();
            if let Some(gate) = gate {
                gate.pass().await;
            }
            let call = request.call_id.as_str().to_string();
            match self.script_for(&request.call_id) {
                PolicyScript::Allow => {
                    let grant = self.grant_for(
                        &request,
                        GrantIdLocal(core_contracts::agent_kernel::GrantId::new(format!(
                            "grant-{call}"
                        ))),
                    );
                    self.mirror(
                        &request,
                        PolicyDecision::Allow(grant.clone()),
                        &format!("mirror-{call}"),
                    )
                    .await?;
                    Ok(PolicyDecision::Allow(grant))
                }
                PolicyScript::Deny => {
                    let fact = DenialFact {
                        reason: DenialReason::Rejected,
                        message: "policy denied".to_string(),
                    };
                    self.mirror(
                        &request,
                        PolicyDecision::Deny(fact.clone()),
                        &format!("mirror-deny-{call}"),
                    )
                    .await?;
                    Ok(PolicyDecision::Deny(fact))
                }
                PolicyScript::NeedApproval => {
                    let approval = ApprovalRef {
                        approval_id: ApprovalId::new(format!("approval-{call}")),
                        turn_id: request.turn_id.clone(),
                        run_id: request.run_id.clone(),
                        call_id: request.call_id.clone(),
                        args_digest: request.args_digest.clone(),
                        tool_binding_digest: request.tool_binding_digest.clone(),
                        requested_at: now(),
                    };
                    self.pending
                        .lock()
                        .unwrap()
                        .insert(approval.approval_id.clone(), request.clone());
                    self.mirror(
                        &request,
                        PolicyDecision::NeedApproval(approval.clone()),
                        &format!("mirror-pending-{call}"),
                    )
                    .await?;
                    Ok(PolicyDecision::NeedApproval(approval))
                }
            }
        })
    }
    fn resolve<'a>(
        &'a self,
        request: ResolveApproval,
    ) -> BoxFuture<'a, Result<ApprovalResolution, KernelError>> {
        Box::pin(async move {
            let answer = self
                .answers
                .lock()
                .unwrap()
                .get(&request.approval_id)
                .copied();
            let Some(answer) = answer else {
                return Ok(ApprovalResolution::Pending);
            };
            match answer {
                ApprovalAnswer::Approve => {
                    let decision_request = self
                        .pending
                        .lock()
                        .unwrap()
                        .get(&request.approval_id)
                        .cloned()
                        .ok_or_else(|| {
                            KernelError::new(
                                KernelErrorCode::ApprovalUnavailable,
                                "approval request unknown",
                            )
                        })?;
                    let call = decision_request.call_id.as_str().to_string();
                    let grant = self.grant_for(
                        &decision_request,
                        GrantIdLocal(core_contracts::agent_kernel::GrantId::new(format!(
                            "grant-{call}"
                        ))),
                    );
                    self.mirror(
                        &decision_request,
                        PolicyDecision::Allow(grant.clone()),
                        &format!("mirror-resolve-{}", request.approval_id.as_str()),
                    )
                    .await?;
                    Ok(ApprovalResolution::Approved(Box::new(grant)))
                }
                ApprovalAnswer::Deny => Ok(ApprovalResolution::Denied),
                ApprovalAnswer::Expired => Ok(ApprovalResolution::Expired),
                ApprovalAnswer::Revoked => Ok(ApprovalResolution::Revoked),
                ApprovalAnswer::Cancelled => Ok(ApprovalResolution::Cancelled),
            }
        })
    }
}

/// 构造一个最小工具目录摘要。
pub fn catalog_digest(label: &str) -> Digest {
    md(
        "agent_kernel.tool_catalog.v1",
        &serde_json::json!({ "catalog": label }),
    )
}

/// 构造一个工具调用意图。
pub fn intent(
    call: &str,
    tool: &str,
    args: serde_json::Value,
) -> agent_runtime_contracts::agent_kernel::ToolCallIntent {
    agent_runtime_contracts::agent_kernel::ToolCallIntent {
        call_id: CallId::new(call),
        tool_name: tool.to_string(),
        arguments: args,
    }
}
