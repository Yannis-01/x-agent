//! 受信任启动器的审批记录和持久幂等回执。

use super::{ApprovalError, GatewayError, RuntimeDecision, current_unix_time};
use agent_capability_gateway::{CapabilityGateway, CapabilityRequest, PolicyDecision, RiskLevel};
use agent_contracts::{
    ApprovalBindingRecord, AutomaticPolicyDecision, NewApprovalRequest, PolicyEvaluationAudit,
    RuntimeApprovalActor, RuntimeApprovalBinding, RuntimeApprovalDecision,
    RuntimeApprovalDecisionKind, RuntimeApprovalStore, RuntimeApprovalStoreError,
};
use serde_json::json;
use sha2::{Digest, Sha256};

pub(super) fn evaluate(
    gateway: &mut CapabilityGateway,
    store: &dyn RuntimeApprovalStore,
    request: &CapabilityRequest,
    trace_id: &str,
) -> Result<PolicyDecision, ApprovalError> {
    // 审批标识在进程重启后也不可复用。
    let mut bytes = [0; 16];
    getrandom::fill(&mut bytes).map_err(|_| ApprovalError::Unavailable)?;
    let decision = gateway
        .evaluate_with_approval_id(request, format!("approval-http-{}", hex::encode(bytes)))?;
    match &decision {
        PolicyDecision::Allow => {
            persist_automatic_decision(store, request, trace_id, AutomaticPolicyDecision::Allow)?
        }
        PolicyDecision::Deny { .. } => {
            persist_automatic_decision(store, request, trace_id, AutomaticPolicyDecision::Deny)?
        }
        PolicyDecision::RequireApproval {
            approval_id,
            expires_at,
        } => {
            let digest = binding_digest(request);
            let result = store.create_legacy_approval(NewApprovalRequest {
                binding: binding(approval_id, request, &digest),
                plugin_id: &request.plugin_id,
                parameter_digest: &request.parameter_digest,
                risk: risk(request.risk),
                policy_version: &request.policy_version,
                expires_at: *expires_at,
                overview: None,
            });
            if let Err(error) = result {
                gateway.discard_pending_approval(approval_id);
                return Err(error.into());
            }
        }
    }
    Ok(decision)
}

fn persist_automatic_decision(
    store: &dyn RuntimeApprovalStore,
    request: &CapabilityRequest,
    trace_id: &str,
    decision: AutomaticPolicyDecision,
) -> Result<(), ApprovalError> {
    // 能力名、操作、参数摘要和权限集都不作为审计自由文本写入。
    let resource = hash(json!([
        request.plugin_id,
        request.capability,
        request.action
    ]));
    store
        .audit_policy_evaluation(PolicyEvaluationAudit {
            trace_id,
            request_id: &request.request_id,
            subject_id: &request.subject_id,
            session_id: &request.session_id,
            turn_id: &request.turn_id,
            plugin_id: &request.plugin_id,
            plugin_version: &request.plugin_version,
            resource_digest: &resource,
            binding_digest: &binding_digest(request),
            decision,
            now: request.now,
        })
        .map_err(ApprovalError::from)
}

pub(super) struct Command<'a> {
    pub(super) approval_id: &'a str,
    pub(super) request: &'a CapabilityRequest,
    pub(super) idempotency_key: &'a str,
    pub(super) state_version: i64,
    pub(super) decision: RuntimeApprovalDecisionKind,
    pub(super) response: super::ApprovalResponse,
}

pub(super) fn respond(
    gateway: &mut CapabilityGateway,
    store: &dyn RuntimeApprovalStore,
    command: Command<'_>,
) -> Result<(), ApprovalError> {
    let binding = RuntimeApprovalBinding {
        approval_id: command.approval_id.to_owned(),
        subject_id: command.request.subject_id.clone(),
        session_id: command.request.session_id.clone(),
        turn_id: command.request.turn_id.clone(),
        binding_digest: binding_digest(command.request),
    };
    let decision_digest = hash(json!([
        command.request.request_id,
        command.decision.as_str()
    ]));
    let record = RuntimeApprovalDecision {
        binding: &binding,
        request_id: &command.request.request_id,
        idempotency_key: command.idempotency_key,
        decision_digest: &decision_digest,
        decision: command.decision,
        turn_state_version: command.state_version,
        now: command.request.now,
    };
    if store.replay_decision(record)? {
        return Ok(());
    }
    // 持有同一网关锁直至持久提交，通过校验的决定才在进程内可见。
    let current = gateway.authorize(command.approval_id, command.request)?;
    if !matches!(current, PolicyDecision::RequireApproval { .. }) {
        return Err(GatewayError::ApprovalAlreadyResolved.into());
    }
    store.commit_decision(record, RuntimeApprovalActor::Trusted)?;
    Ok(gateway.respond(command.approval_id, command.request, command.response)?)
}

pub(super) fn verify(
    store: &dyn RuntimeApprovalStore,
    approval_id: &str,
    request: &CapabilityRequest,
    decision: &PolicyDecision,
) -> Result<(), ApprovalError> {
    let digest = binding_digest(request);
    Ok(store.verify_legacy_approval(
        &binding(approval_id, request, &digest),
        request.now,
        matches!(decision, PolicyDecision::Allow),
    )?)
}

pub(super) fn respond_linked(
    state: &crate::ServerState,
    approval_id: &str,
    input: &RuntimeDecision,
    decision: RuntimeApprovalDecisionKind,
    owner: Option<&super::owner::Owner>,
    expected_session: Option<&str>,
) -> Result<(), ApprovalError> {
    if !is_runtime_approval_id(approval_id) {
        return Err(ApprovalError::NotFound);
    }
    let store = state.runtime_approval().ok_or(ApprovalError::Unavailable)?;
    let binding = store.binding(approval_id)?.ok_or(ApprovalError::NotFound)?;
    if owner.is_some_and(|owner| owner.subject != binding.subject_id)
        || expected_session.is_some_and(|session| session != binding.session_id)
    {
        return Err(ApprovalError::NotFound);
    }
    let decision_digest = hash(json!([input.request_id, decision.as_str()]));
    let record = RuntimeApprovalDecision {
        binding: &binding,
        request_id: &input.request_id,
        idempotency_key: &input.idempotency_key,
        decision_digest: &decision_digest,
        decision,
        turn_state_version: input.turn_state_version,
        now: current_unix_time()?,
    };
    if store.replay_decision(record)? {
        return Ok(());
    }
    let committed = {
        // 首次批准须由当前 Policy 代接纳，代际卸载等待这次事务结束。
        // 权限仍由实际执行入口复验。历史回执和终止决定无需进入 Policy。
        let _policy = if decision == RuntimeApprovalDecisionKind::Approved {
            Some(state.lock_policy().ok_or(ApprovalError::Unavailable)?)
        } else {
            None
        };
        let actor = owner.map_or(RuntimeApprovalActor::Trusted, |owner| {
            RuntimeApprovalActor::OwnerDevice(&owner.device)
        });
        store.commit_decision(record, actor)
    };
    match committed {
        Ok(()) => Ok(()),
        Err(error) => {
            // 两个相同决定可能先后通过读取。输掉 CAS 后再核对原回执。
            if error == RuntimeApprovalStoreError::StateConflict && store.replay_decision(record)? {
                Ok(())
            } else {
                Err(error.into())
            }
        }
    }
}

pub(crate) fn is_runtime_approval_id(id: &str) -> bool {
    id.strip_prefix("approval-turn-").is_some_and(|reply| {
        reply.len() == 32
            && reply
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    })
}

pub(crate) fn binding<'a>(
    approval_id: &'a str,
    request: &'a CapabilityRequest,
    digest: &'a str,
) -> ApprovalBindingRecord<'a> {
    ApprovalBindingRecord {
        approval_id,
        subject_id: &request.subject_id,
        session_id: &request.session_id,
        turn_id: &request.turn_id,
        binding_digest: digest,
    }
}

pub(crate) fn binding_digest(request: &CapabilityRequest) -> String {
    hash(json!([
        request.subject_id,
        request.session_id,
        request.turn_id,
        request.plugin_id,
        request.plugin_version,
        request.capability,
        request.action,
        request.parameter_digest,
        request.permissions,
        risk(request.risk),
        request.policy_version,
    ]))
}

fn hash(value: serde_json::Value) -> String {
    format!("{:x}", Sha256::digest(value.to_string().as_bytes()))
}

pub(crate) fn risk(level: RiskLevel) -> &'static str {
    match level {
        RiskLevel::Low => "low",
        RiskLevel::Medium => "medium",
        RiskLevel::High => "high",
        RiskLevel::Critical => "critical",
    }
}
