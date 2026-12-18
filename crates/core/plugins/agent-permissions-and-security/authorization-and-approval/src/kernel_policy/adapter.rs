//! AgentKernel v1 PolicyService adapter (ports.md 4.6, storage_and_policy.md
//! 3.5/3.6, commit_and_recovery.md 3.1).
//!
//! The adapter reuses the existing CapabilityGateway (GatewayAccess) for rule
//! adjudication and owns the kernel approval truth in an ApprovalLedger. Every
//! Allow / approval / denial / revocation / expiry is synchronised into the
//! commit gate's readable grant mirror through the restricted
//! ExecutionGrantMirrorWriter granted by the RunStore provider at assembly; an
//! unconfirmed mirror never reports Allow (fail closed, PolicyUnavailable).
//!
//! The session-bound RuntimeApprovalStore is not driven here: its
//! active_turn_version requires a live session turn that kernel Turn/Run/Call
//! DTOs do not carry, and storage_and_policy.md 1.2 separates the two domains.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};

use agent_runtime_contracts::agent_kernel::{
    ExecutionGrantMirrorWriter, GrantMirrorReceipt, GrantMirrorWrite, PolicyDecision,
    PolicyDecisionRequest, PolicyService, ResolveApproval,
};
use chrono::{DateTime, SecondsFormat, Utc};
use core_contracts::ApprovalId;
use core_contracts::agent_kernel::{
    ApprovalRef, ApprovalResolution, CallId, DenialFact, DenialReason, Digest, DigestAlgorithm,
    ExecutionGrant, GrantId, GrantKind, KernelError, KernelErrorCode, OperationId, Timestamp,
};
use futures_util::future::BoxFuture;
use sha2::Digest as _;

use crate::gateway::{
    CapabilityGateway, CapabilityRequest, GatewayError, PolicyDecision as GatewayDecision,
    RiskLevel,
};

use super::ledger::{ApprovalLedger, ApprovalRecord, ApprovalState};

/// Capability binding of one tool, supplied by the host at assembly. The kernel
/// decision request carries only digests, so the policy boundary materialises the
/// capability descriptor keyed by tool_binding_digest.
#[derive(Clone, Debug)]
pub struct ToolCapability {
    /// Owning plugin identity registered with the gateway.
    pub plugin_id: String,
    /// Plugin version bound into the approval.
    pub plugin_version: String,
    /// Capability name adjudicated by the gateway rules.
    pub capability: String,
    /// Action bound into the approval.
    pub action: String,
    /// Declared permissions the gateway allowlists.
    pub permissions: BTreeSet<String>,
    /// Risk level driving Allow vs RequireApproval.
    pub risk: RiskLevel,
}

/// Assembly input: the shared gateway, the approval ledger, the restricted mirror
/// writer granted by the RunStore, and the tool capability boundary.
/// 工具运行时在放行之前得出的权限检查结论。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ToolPermissionVerdict {
    /// 可以执行，无需用户确认。
    Allow,
    /// 不可以执行。
    Deny,
    /// 需要用户确认后才能执行。
    Ask {
        /// Host session used for public approval routing.
        session_id: Option<String>,
        /// Canonical tool name from the frozen preparation.
        tool_name: String,
    },
    /// 本次调用暂不执行；不是权限拒绝，也不是用户审批请求。
    Deferred,
    /// 尚未得出结论，或检查过程出错：此时不得执行。
    Unavailable,
}

/// 按调用编号查询工具运行时在放行之前得出的权限检查结论。
pub type ToolVerdictLookup = Arc<
    dyn Fn(
            &core_contracts::agent_kernel::RunId,
            &CallId,
        ) -> Result<ToolPermissionVerdict, KernelError>
        + Send
        + Sync,
>;

/// 宿主权限适配器的依赖：共享规则、持久审批账本及受限授权镜像写者。
#[derive(Clone)]
pub struct KernelPolicyAssembly {
    /// Required host policy, independent of HTTP and tool execution timeouts.
    pub approval_deadline: super::ApprovalDeadlinePolicy,
    /// Shared rule gateway (the same handle the codeagent.policy service uses).
    pub gateway: Arc<Mutex<CapabilityGateway>>,
    /// Kernel approval truth backend.
    pub ledger: Arc<dyn ApprovalLedger>,
    /// Restricted grant-mirror writer granted by the RunStore provider.
    pub writer: Arc<dyn ExecutionGrantMirrorWriter>,
    /// Tool capability boundary keyed by tool_binding_digest hex.
    pub tools: BTreeMap<String, ToolCapability>,
    /// Tools whose pure Before verdict comes from Tool Runtime. Ask must pass
    /// through this adapter's durable approval ledger before a grant is issued.
    pub legacy_permission_tools: std::collections::BTreeSet<String>,
    /// 查询工具运行时在放行之前得出的权限检查结论；缺席时这类工具一律按不可执行处理。
    pub tool_verdict: Option<ToolVerdictLookup>,
}

/// Object-safe AgentKernel v1 PolicyService implementation.
pub struct KernelPolicyAdapter {
    approval_deadline: super::ApprovalDeadlinePolicy,
    gateway: Arc<Mutex<CapabilityGateway>>,
    ledger: Arc<dyn ApprovalLedger>,
    writer: Arc<dyn ExecutionGrantMirrorWriter>,
    tools: BTreeMap<String, ToolCapability>,
    legacy_permission_tools: std::collections::BTreeSet<String>,
    tool_verdict: Option<ToolVerdictLookup>,
}

impl KernelPolicyAdapter {
    /// Builds the adapter from the assembly input.
    pub fn new(assembly: KernelPolicyAssembly) -> Self {
        Self {
            approval_deadline: assembly.approval_deadline,
            gateway: assembly.gateway,
            ledger: assembly.ledger,
            writer: assembly.writer,
            tools: assembly.tools,
            legacy_permission_tools: assembly.legacy_permission_tools,
            tool_verdict: assembly.tool_verdict,
        }
    }

    /// Records an approval answer (the approval-response path). The decision is
    /// committed to the ledger with terminal-state protection and synchronised
    /// into the grant mirror before it is reported effective.
    pub async fn record_decision(
        &self,
        approval_id: &ApprovalId,
        target: ApprovalState,
        idempotency_key: &str,
    ) -> Result<(), KernelError> {
        self.record_decision_with_feedback(approval_id, target, idempotency_key, None)
            .await
    }

    /// Records an answer together with the feedback a user supplied when denying.
    pub async fn record_decision_with_feedback(
        &self,
        approval_id: &ApprovalId,
        target: ApprovalState,
        idempotency_key: &str,
        denial_message: Option<&str>,
    ) -> Result<(), KernelError> {
        let record = self
            .ledger
            .load(approval_id)?
            .ok_or_else(approval_missing)?;
        let denial_message = denial_message.filter(|_| target == ApprovalState::Denied);
        let decision_digest = decision_digest(approval_id, target);
        self.ledger.decide(
            approval_id,
            target,
            idempotency_key,
            &decision_digest,
            denial_message,
        )?;
        let decision = self.resolution_decision(&record, target)?;
        let operation = mirror_operation(approval_id, target.as_str());
        self.mirror(&record.request, decision, &operation).await?;
        Ok(())
    }

    /// Revokes an approved grant before consumption; consumed history is kept.
    pub async fn revoke(
        &self,
        approval_id: &ApprovalId,
        idempotency_key: &str,
    ) -> Result<(), KernelError> {
        self.record_decision(approval_id, ApprovalState::Revoked, idempotency_key)
            .await
    }

    fn template(&self, request: &PolicyDecisionRequest) -> Result<&ToolCapability, KernelError> {
        self.tools
            .get(request.tool_binding_digest.value.as_str())
            .ok_or_else(|| {
                KernelError::new(
                    KernelErrorCode::BindingChanged,
                    "tool binding is not registered in the policy boundary",
                )
            })
    }

    fn issue_grant(
        &self,
        request: &PolicyDecisionRequest,
        approval_id: Option<&ApprovalId>,
        expires_at: Option<u64>,
        issued_at: Timestamp,
    ) -> Result<ExecutionGrant, KernelError> {
        let grant_id = grant_identity(request, approval_id);
        let expires_at = match expires_at {
            // SQLite stores the no-deadline sentinel; it is not a calendar date.
            Some(secs) if secs == i64::MAX as u64 => None,
            Some(secs) => Some(unix_timestamp(secs)?),
            None => None,
        };
        Ok(ExecutionGrant {
            schema_version: 1,
            grant_id,
            turn_id: request.turn_id.clone(),
            run_id: request.run_id.clone(),
            call_id: request.call_id.clone(),
            subject_digest: request.subject_digest.clone(),
            args_digest: request.args_digest.clone(),
            tool_binding_digest: request.tool_binding_digest.clone(),
            policy_generation: request.policy_generation,
            permission_boundary_digest: request.permission_boundary_digest.clone(),
            kind: GrantKind::Once,
            issued_at,
            expires_at,
        })
    }

    /// 工具运行时判定本次调用需要用户确认：登记待审批并返回「需要审批」。
    ///
    /// 不签发许可；用户答复后再由门事务签发。人工审批不设期限：没有答复不等于
    /// 拒绝，等待时长由宿主的审批路由负责，不与工具执行或请求超时共用。
    ///
    /// 账本把有效期存为 64 位有符号整数，故「不过期」取该范围的上界，而不是 `u64::MAX`。
    async fn raise_approval(
        &self,
        request: &PolicyDecisionRequest,
        session_id: Option<String>,
        tool_name: String,
    ) -> Result<PolicyDecision, KernelError> {
        let approval_id = approval_identity(request)?;
        let requested_at = now_timestamp();
        self.ledger.create(&ApprovalRecord {
            session_id: session_id.clone(),
            tool_name: Some(tool_name.clone()),
            approval_id: approval_id.clone(),
            request: request.clone(),
            expires_at: self.approval_deadline.expires_at(unix_now())?,
            requested_at,
            state: ApprovalState::Pending,
            idempotency_key: None,
            decision_digest: None,
            denial_message: None,
        })?;
        let record = self.ledger.load(&approval_id)?.ok_or_else(|| {
            KernelError::new(
                KernelErrorCode::ApprovalUnavailable,
                "created approval is not readable",
            )
        })?;
        let approval = approval_ref(&record);
        let operation = mirror_operation(&approval_id, "pending");
        self.mirror(
            request,
            PolicyDecision::NeedApproval(approval.clone()),
            &operation,
        )
        .await?;
        Ok(PolicyDecision::NeedApproval(approval))
    }

    fn resolution_decision(
        &self,
        record: &ApprovalRecord,
        state: ApprovalState,
    ) -> Result<PolicyDecision, KernelError> {
        match state {
            ApprovalState::Pending => Ok(PolicyDecision::NeedApproval(approval_ref(record))),
            ApprovalState::Approved => {
                let grant = self.issue_grant(
                    &record.request,
                    Some(&record.approval_id),
                    Some(record.expires_at),
                    record.requested_at.clone(),
                )?;
                Ok(PolicyDecision::Allow(grant))
            }
            ApprovalState::Denied => Ok(PolicyDecision::Deny(DenialFact {
                reason: DenialReason::Rejected,
                message: record
                    .denial_message
                    .clone()
                    .unwrap_or_else(|| "approval denied".to_string()),
            })),
            ApprovalState::Cancelled => Ok(PolicyDecision::Deny(DenialFact {
                reason: DenialReason::Rejected,
                message: "approval cancelled".to_string(),
            })),
            ApprovalState::Expired => Ok(PolicyDecision::Deny(DenialFact {
                reason: DenialReason::GrantExpired,
                message: "approval expired before resolution".to_string(),
            })),
            ApprovalState::Revoked => Ok(PolicyDecision::Deny(DenialFact {
                reason: DenialReason::GrantRevoked,
                message: "grant revoked before execution".to_string(),
            })),
        }
    }

    async fn mirror(
        &self,
        request: &PolicyDecisionRequest,
        decision: PolicyDecision,
        operation: &OperationId,
    ) -> Result<GrantMirrorReceipt, KernelError> {
        let request_digest = mirror_request_digest(request, &decision, operation)?;
        let write = GrantMirrorWrite {
            decision_request: request.clone(),
            decision,
            operation_id: operation.clone(),
            request_digest,
        };
        self.writer.apply(write).await.map_err(mirror_error)
    }
}

impl PolicyService for KernelPolicyAdapter {
    fn decide<'a>(
        &'a self,
        request: PolicyDecisionRequest,
    ) -> BoxFuture<'a, Result<PolicyDecision, KernelError>> {
        Box::pin(async move {
            validate_request(&request)?;
            // Reconnect after a crash between the approval ledger/mirror and
            // the kernel's WaitingExternal commit. Never create a second ask
            // for the same immutable call and authorization boundary.
            let approval_id = approval_identity(&request)?;
            if let Some(record) = self.ledger.load(&approval_id)? {
                if record.request != request {
                    return Err(KernelError::new(
                        KernelErrorCode::BindingChanged,
                        "approval identity is bound to a different request",
                    ));
                }
                let decision = self.resolution_decision(&record, record.state)?;
                let operation = mirror_operation(&approval_id, record.state.as_str());
                self.mirror(&request, decision.clone(), &operation).await?;
                return Ok(decision);
            }
            if self
                .legacy_permission_tools
                .contains(request.tool_binding_digest.value.as_str())
            {
                // 这类工具的业务权限由工具运行时裁决，但裁决结论必须在放行之前得出：
                // 用户尚未答复时不得签发许可。没有查询途径就无从得知结论，按不可执行处理。
                let verdict = match &self.tool_verdict {
                    Some(lookup) => lookup(&request.run_id, &request.call_id)?,
                    None => ToolPermissionVerdict::Unavailable,
                };
                return match verdict {
                    ToolPermissionVerdict::Allow => {
                        let grant = self.issue_grant(&request, None, None, now_timestamp())?;
                        let digest = grant_content_digest(&request, None)?;
                        let operation = content_operation("tool-runtime-allowed", &digest);
                        self.mirror(&request, PolicyDecision::Allow(grant.clone()), &operation)
                            .await?;
                        Ok(PolicyDecision::Allow(grant))
                    }
                    ToolPermissionVerdict::Ask {
                        session_id,
                        tool_name,
                    } => {
                        // 需要用户确认：登记待审批并停下，不签发许可；答复后再由门签发。
                        self.raise_approval(&request, session_id, tool_name).await
                    }
                    ToolPermissionVerdict::Deferred => Err(KernelError::new(
                        KernelErrorCode::PolicyUnavailable,
                        "tool runtime deferred the call",
                    )),
                    ToolPermissionVerdict::Deny | ToolPermissionVerdict::Unavailable => {
                        let fact = DenialFact {
                            reason: DenialReason::Rejected,
                            message: match verdict {
                                ToolPermissionVerdict::Deny => {
                                    "tool runtime denied the call before dispatch".to_owned()
                                }
                                _ => "tool runtime permission verdict is unavailable".to_owned(),
                            },
                        };
                        let digest = grant_content_digest(&request, None)?;
                        let operation = content_operation("tool-runtime-denied", &digest);
                        self.mirror(&request, PolicyDecision::Deny(fact.clone()), &operation)
                            .await?;
                        Ok(PolicyDecision::Deny(fact))
                    }
                };
            }
            let template = self.template(&request)?;
            let capability = capability_request(&request, template);
            let gateway_decision = {
                let mut gateway = self.gateway.lock().map_err(|_| poisoned())?;
                gateway
                    .evaluate_with_approval_id(&capability, approval_id.as_str().to_string())
                    .map_err(map_gateway_error)?
            };
            match gateway_decision {
                GatewayDecision::Allow => {
                    let grant = self.issue_grant(&request, None, None, now_timestamp())?;
                    let digest = grant_content_digest(&request, None)?;
                    let operation = content_operation("allow", &digest);
                    self.mirror(&request, PolicyDecision::Allow(grant.clone()), &operation)
                        .await?;
                    Ok(PolicyDecision::Allow(grant))
                }
                GatewayDecision::Deny { reason } => {
                    let fact = DenialFact {
                        reason: DenialReason::Rejected,
                        message: reason,
                    };
                    let digest = grant_content_digest(&request, None)?;
                    let operation = content_operation("deny", &digest);
                    self.mirror(&request, PolicyDecision::Deny(fact.clone()), &operation)
                        .await?;
                    Ok(PolicyDecision::Deny(fact))
                }
                GatewayDecision::RequireApproval { .. } => {
                    let expires_at = self.approval_deadline.expires_at(unix_now())?;
                    let requested_at = now_timestamp();
                    self.ledger.create(&ApprovalRecord {
                        session_id: None,
                        tool_name: None,
                        approval_id: approval_id.clone(),
                        request: request.clone(),
                        expires_at,
                        requested_at,
                        state: ApprovalState::Pending,
                        idempotency_key: None,
                        decision_digest: None,
                        denial_message: None,
                    })?;
                    let record = self.ledger.load(&approval_id)?.ok_or_else(|| {
                        KernelError::new(
                            KernelErrorCode::ApprovalUnavailable,
                            "created approval is not readable",
                        )
                    })?;
                    let approval = approval_ref(&record);
                    let operation = mirror_operation(&approval_id, "pending");
                    self.mirror(
                        &request,
                        PolicyDecision::NeedApproval(approval.clone()),
                        &operation,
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
            core_contracts::agent_kernel::validate_kernel_id(request.approval_id.as_str())?;
            let record = self
                .ledger
                .load(&request.approval_id)?
                .ok_or_else(approval_missing)?;
            if record.request.turn_id != request.turn_id || record.request.run_id != request.run_id
            {
                return Err(KernelError::new(
                    KernelErrorCode::StaleRun,
                    "approval belongs to another Turn or Run",
                ));
            }
            let mut state = record.state;
            if matches!(state, ApprovalState::Pending | ApprovalState::Approved)
                && unix_now() >= record.expires_at
            {
                let digest = decision_digest(&request.approval_id, ApprovalState::Expired);
                self.ledger.decide(
                    &request.approval_id,
                    ApprovalState::Expired,
                    request.operation_id.as_str(),
                    &digest,
                    None,
                )?;
                state = ApprovalState::Expired;
            }
            let decision = self.resolution_decision(&record, state)?;
            let operation = mirror_operation(&request.approval_id, state.as_str());
            self.mirror(&record.request, decision, &operation).await?;
            Ok(match state {
                ApprovalState::Pending => ApprovalResolution::Pending,
                ApprovalState::Approved => {
                    let grant = self.issue_grant(
                        &record.request,
                        Some(&record.approval_id),
                        Some(record.expires_at),
                        record.requested_at.clone(),
                    )?;
                    ApprovalResolution::Approved(Box::new(grant))
                }
                ApprovalState::Denied => ApprovalResolution::Denied,
                ApprovalState::Cancelled => ApprovalResolution::Cancelled,
                ApprovalState::Expired => ApprovalResolution::Expired,
                ApprovalState::Revoked => ApprovalResolution::Revoked,
            })
        })
    }
}

fn approval_missing() -> KernelError {
    KernelError::new(
        KernelErrorCode::ApprovalUnavailable,
        "approval record does not exist",
    )
}

fn poisoned() -> KernelError {
    KernelError::new(KernelErrorCode::Internal, "policy gateway lock is poisoned")
}

fn validate_request(request: &PolicyDecisionRequest) -> Result<(), KernelError> {
    for id in [
        request.turn_id.as_str(),
        request.run_id.as_str(),
        request.call_id.as_str(),
        request.subject.subject_id.as_str(),
    ] {
        core_contracts::agent_kernel::validate_kernel_id(id)?;
    }
    for digest in [
        &request.subject_digest,
        &request.args_digest,
        &request.tool_binding_digest,
        &request.permission_boundary_digest,
    ] {
        digest.validate()?;
    }
    Ok(())
}

fn capability_request(
    request: &PolicyDecisionRequest,
    template: &ToolCapability,
) -> CapabilityRequest {
    CapabilityRequest {
        request_id: request.call_id.as_str().to_string(),
        subject_id: request.subject.subject_id.as_str().to_string(),
        session_id: request.turn_id.as_str().to_string(),
        turn_id: request.turn_id.as_str().to_string(),
        plugin_id: template.plugin_id.clone(),
        plugin_version: template.plugin_version.clone(),
        capability: template.capability.clone(),
        action: template.action.clone(),
        parameter_digest: request.args_digest.value.clone(),
        permissions: template.permissions.clone(),
        risk: template.risk,
        policy_version: format!("gen-{}", request.policy_generation),
        now: unix_now(),
    }
}

fn map_gateway_error(error: GatewayError) -> KernelError {
    let code = match error {
        GatewayError::InvalidField(_) => KernelErrorCode::InvalidInput,
        GatewayError::ApprovalNotFound(_) => KernelErrorCode::ApprovalUnavailable,
        GatewayError::ApprovalBindingMismatch => KernelErrorCode::BindingChanged,
        GatewayError::ApprovalExpired => KernelErrorCode::ApprovalUnavailable,
        GatewayError::ApprovalAlreadyResolved => KernelErrorCode::IdempotencyConflict,
        GatewayError::PermissionDenied(_) => KernelErrorCode::PolicyUnavailable,
    };
    KernelError::new(code, "capability gateway rejected the decision request")
}

fn mirror_error(error: KernelError) -> KernelError {
    match error.code {
        KernelErrorCode::Unavailable
        | KernelErrorCode::Internal
        | KernelErrorCode::CommitUnknown
        | KernelErrorCode::NotReady
        | KernelErrorCode::ResourceExhausted => KernelError::new(
            KernelErrorCode::PolicyUnavailable,
            "grant mirror is unavailable; permission is not effective",
        ),
        _ => error,
    }
}

fn approval_ref(record: &ApprovalRecord) -> ApprovalRef {
    ApprovalRef {
        approval_id: record.approval_id.clone(),
        turn_id: record.request.turn_id.clone(),
        run_id: record.request.run_id.clone(),
        call_id: record.request.call_id.clone(),
        args_digest: record.request.args_digest.clone(),
        tool_binding_digest: record.request.tool_binding_digest.clone(),
        requested_at: record.requested_at.clone(),
    }
}

fn mirror_operation(approval_id: &ApprovalId, label: &str) -> OperationId {
    OperationId::new(format!("mirror-{label}-{}", approval_id.as_str()))
}

fn content_operation(label: &str, digest: &Digest) -> OperationId {
    OperationId::new(format!("mirror-{label}-{}", digest.value))
}

fn grant_identity(request: &PolicyDecisionRequest, approval_id: Option<&ApprovalId>) -> GrantId {
    let digest = grant_content_digest(request, approval_id)
        .map(|digest| digest.value)
        .unwrap_or_else(|_| sha256_hex(request.call_id.as_str().as_bytes()));
    GrantId::new(format!("grant-{digest}"))
}

fn grant_content_digest(
    request: &PolicyDecisionRequest,
    approval_id: Option<&ApprovalId>,
) -> Result<Digest, KernelError> {
    let value = serde_json::json!({
        "approval_id": approval_id.map(|id| id.as_str()),
        "turn_id": request.turn_id,
        "run_id": request.run_id,
        "call_id": request.call_id,
        "subject_digest": request.subject_digest,
        "args_digest": request.args_digest,
        "tool_binding_digest": request.tool_binding_digest,
        "policy_generation": request.policy_generation,
        "permission_boundary_digest": request.permission_boundary_digest,
    });
    // PolicyDecisionRequest 无 schema_version 字段：信封用候选默认 1（待冻结）。
    domain_digest(
        "agent_kernel.grant_identity.v1",
        CANDIDATE_SCHEMA_VERSION,
        &value,
    )
}

fn decision_digest(approval_id: &ApprovalId, target: ApprovalState) -> String {
    let value = serde_json::json!({
        "approval_id": approval_id.as_str(),
        "decision": target.as_str(),
    });
    canonical_json(&value)
        .map(|text| sha256_hex(text.as_bytes()))
        .unwrap_or_else(|_| sha256_hex(approval_id.as_str().as_bytes()))
}

fn mirror_request_digest(
    request: &PolicyDecisionRequest,
    decision: &PolicyDecision,
    operation: &OperationId,
) -> Result<Digest, KernelError> {
    let value = serde_json::json!({
        "decision_request": request,
        "decision": decision,
        "operation_id": operation,
    });
    // 镜像写请求投影无 DTO schema_version：信封用候选默认 1（待冻结）。
    domain_digest(
        "agent_kernel.grant_mirror_write.v1",
        CANDIDATE_SCHEMA_VERSION,
        &value,
    )
}

fn approval_identity(request: &PolicyDecisionRequest) -> Result<ApprovalId, KernelError> {
    let value = serde_json::to_value(request).map_err(|_| {
        KernelError::new(
            KernelErrorCode::InvalidInput,
            "approval binding cannot be encoded",
        )
    })?;
    let digest = domain_digest(
        "agent_kernel.approval_request.v1",
        CANDIDATE_SCHEMA_VERSION,
        &value,
    )?;
    Ok(ApprovalId::new(format!("approval-kernel-{}", digest.value)))
}

fn now_timestamp() -> Timestamp {
    Timestamp(Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true))
}

fn unix_now() -> u64 {
    u64::try_from(Utc::now().timestamp()).unwrap_or(0)
}

fn unix_timestamp(secs: u64) -> Result<Timestamp, KernelError> {
    let secs = i64::try_from(secs)
        .map_err(|_| KernelError::new(KernelErrorCode::InvalidInput, "timestamp overflow"))?;
    let datetime = DateTime::<Utc>::from_timestamp(secs, 0)
        .ok_or_else(|| KernelError::new(KernelErrorCode::InvalidInput, "timestamp out of range"))?;
    Ok(Timestamp(
        datetime.to_rfc3339_opts(SecondsFormat::Millis, true),
    ))
}

fn sha256_hex(bytes: &[u8]) -> String {
    let output = sha2::Sha256::digest(bytes);
    let mut hex = String::with_capacity(64);
    for byte in output {
        use std::fmt::Write as _;
        let _ = write!(hex, "{byte:02x}");
    }
    hex
}

/// Candidate default envelope schema_version for policy digests whose payload
/// has no DTO schema_version field (grant identity / mirror write projections).
/// Documented candidate value pending contract freeze; must stay consistent
/// with the agent-kernel digest module's CANDIDATE_SCHEMA_VERSION.
const CANDIDATE_SCHEMA_VERSION: u32 = 1;

/// Structured digest aligned to the candidate target envelope
/// `{domain, schema_version, payload}` (contract_freeze.md 3.3 line 163,
/// candidate_pending_freeze): compose the envelope, RFC 8785 canonical JSON,
/// SHA-256 over the canonical UTF-8 bytes. Same algorithm as the agent-kernel
/// reference digest module; domains are bound inside the hashed envelope and
/// must never be compared across domains.
fn domain_digest(
    domain: &str,
    schema_version: u32,
    value: &serde_json::Value,
) -> Result<Digest, KernelError> {
    let envelope = serde_json::json!({
        "domain": domain,
        "schema_version": schema_version,
        "payload": value,
    });
    let canonical = canonical_json(&envelope)?;
    Digest::new(
        DigestAlgorithm::Sha256Rfc8785,
        sha256_hex(canonical.as_bytes()),
    )
}

fn canonical_json(value: &serde_json::Value) -> Result<String, KernelError> {
    let mut out = String::new();
    write_canonical(value, &mut out)?;
    Ok(out)
}

fn write_canonical(value: &serde_json::Value, out: &mut String) -> Result<(), KernelError> {
    match value {
        serde_json::Value::Object(map) => {
            let mut entries: Vec<(&String, &serde_json::Value)> = map.iter().collect();
            entries.sort_by(|left, right| left.0.cmp(right.0));
            out.push('{');
            for (index, (key, item)) in entries.iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                let key_text = serde_json::to_string(key).map_err(|_| {
                    KernelError::new(KernelErrorCode::Internal, "canonical key encoding failed")
                })?;
                out.push_str(&key_text);
                out.push(':');
                write_canonical(item, out)?;
            }
            out.push('}');
        }
        serde_json::Value::Array(items) => {
            out.push('[');
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                write_canonical(item, out)?;
            }
            out.push(']');
        }
        scalar => {
            let text = serde_json::to_string(scalar).map_err(|_| {
                KernelError::new(
                    KernelErrorCode::Internal,
                    "canonical scalar encoding failed",
                )
            })?;
            out.push_str(&text);
        }
    }
    Ok(())
}
