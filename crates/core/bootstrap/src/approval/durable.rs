//! 受信任启动器的审批记录和持久幂等回执。

use super::{ApprovalError, RuntimeDecision, current_unix_time};
use authorization_and_approval_contracts::{
    ApprovalBindingRecord, RuntimeApprovalActor, RuntimeApprovalDecision,
    RuntimeApprovalDecisionKind, RuntimeApprovalStoreError,
};
use codeagent_plugin_authorization_and_approval::gateway::{
    CapabilityRequest, RiskLevel,
};
use serde_json::json;
use sha2::{Digest, Sha256};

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

pub(crate) use core_contracts::capability::binding_digest;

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
