//! 受批准副作用的派发与证据契约，由可信应用适配器实现。

use super::files::hash;
use crate::ServerState;
use agent_capability_gateway::{CapabilityRequest, RiskLevel};
use agent_contracts::{
    ApprovalBindingRecord, ApprovalId, CallContext, EffectLedgerError, EffectReplay, ErrorCategory,
    ExternalInvocationIntent, ExternalInvocationKind, ExternalInvocationTarget,
    InvocationAdmission,
};
use agent_kernel::{ApprovalCapability, ApprovalRisk, Budget};
use std::{io, time::UNIX_EPOCH};

#[cfg(test)]
#[path = "../../tests/unit/side_effects/effect/tests.rs"]
mod tests;

#[derive(Clone, Copy)]
pub(super) struct EffectKey<'a> {
    pub invocation_id: &'a str,
    pub request_digest: &'a str,
}

/// 可返回给协调器的有界引用，正文和本机路径由驱动留在各自的存储中。
pub(super) struct ConfirmedReference(String);

impl ConfirmedReference {
    pub fn new(reference: String) -> Option<Self> {
        (!reference.is_empty()
            && reference.len() <= 512
            && reference.bytes().all(|byte| {
                byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-' | b':')
            }))
        .then_some(Self(reference))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn into_string(self) -> String {
        self.0
    }
}

/// 当前驱动只能确认同种类、同插件和版本的调用。查询证据不能重新执行副作用。
pub(super) trait EffectEvidence {
    fn descriptor(&self) -> EffectDescriptor<'_>;
    fn verify_effect(&self, key: EffectKey<'_>) -> io::Result<Option<ConfirmedReference>>;
}

#[derive(Clone, Copy)]
pub(super) struct EffectDescriptor<'a> {
    pub kind: ExternalInvocationKind,
    pub plugin_id: &'a str,
    pub plugin_version: &'a str,
    pub capability: &'static str,
    pub action: &'static str,
    pub required_permissions: &'static [&'static str],
    pub policy_version: &'a str,
    pub package_digest: Option<&'a str>,
}

impl<'a> EffectDescriptor<'a> {
    pub fn target(self) -> Option<ExternalInvocationTarget<'a>> {
        Some(ExternalInvocationTarget {
            package_digest: self.package_digest?,
            capability: self.capability,
            action: self.action,
        })
    }
}

pub(super) struct ApprovedEffect<'a> {
    pub capability: ApprovalCapability,
    pub approval: &'a ApprovalId,
    pub context: &'a CallContext,
    pub turn_version: i64,
    pub budget: Budget,
}

pub(super) enum DispatchOutcome {
    Confirmed(ConfirmedReference),
    Denied,
}

pub(super) enum PublicationFailure {
    NotPublished(ErrorCategory),
    Uncertain,
}

pub(super) fn dispatch<D: EffectEvidence>(
    state: &ServerState,
    attempt: ApprovedEffect<'_>,
    driver: &D,
    publish: impl FnOnce(EffectKey<'_>) -> Result<(), PublicationFailure>,
) -> Result<DispatchOutcome, ErrorCategory> {
    let ledger = state.effect_ledger().ok_or(ErrorCategory::Unavailable)?;
    check_active(attempt.context)?;
    let request = capability_request(attempt.capability, attempt.context)?;
    let descriptor = driver.descriptor();
    let target = descriptor.target();
    if request.plugin_id != descriptor.plugin_id
        || request.plugin_version != descriptor.plugin_version
        || request.capability != descriptor.capability
        || request.action != descriptor.action
        || request.policy_version != descriptor.policy_version
        || !descriptor
            .required_permissions
            .iter()
            .all(|permission| request.permissions.contains(*permission))
    {
        return Ok(DispatchOutcome::Denied);
    }
    let digest = crate::approval::binding_digest(&request);
    let binding = ApprovalBindingRecord {
        approval_id: attempt.approval.as_str(),
        turn_id: &request.turn_id,
        session_id: &request.session_id,
        subject_id: &request.subject_id,
        binding_digest: &digest,
    };
    let identity = hash(attempt.approval.as_str().as_bytes());
    let key = EffectKey {
        invocation_id: &identity,
        request_digest: &request.parameter_digest,
    };
    let budget = serde_json::to_string(&attempt.budget).map_err(|_| ErrorCategory::Internal)?;
    let intent = ExternalInvocationIntent {
        invocation_id: key.invocation_id,
        turn_id: &request.turn_id,
        session_id: &request.session_id,
        turn_state_version: attempt.turn_version,
        kind: descriptor.kind,
        plugin_id: descriptor.plugin_id,
        plugin_version: descriptor.plugin_version,
        idempotency_key: attempt.approval.as_str(),
        request_digest: key.request_digest,
        budget_snapshot_json: &budget,
    };
    let admission = {
        // 当前权限复核与已批准意图的 FULL 提交使用同一门禁锁。
        let policy = state.lock_policy().ok_or(ErrorCategory::Unavailable)?;
        if !policy.allows_approved_capability(
            descriptor.plugin_id,
            descriptor.capability,
            &request.permissions,
        ) {
            return Ok(DispatchOutcome::Denied);
        }
        check_active(attempt.context)?;
        ledger
            .admit(intent, target, &binding, request.now)
            .map_err(ledger_category)?
    };
    if admission == InvocationAdmission::Existing {
        return match ledger.replay(intent, target).map_err(ledger_category)? {
            EffectReplay::Confirmed(value) => ConfirmedReference::new(value)
                .map(DispatchOutcome::Confirmed)
                .ok_or(ErrorCategory::SideEffectUnknown),
            EffectReplay::NotPublished => Err(ErrorCategory::Unavailable),
            EffectReplay::Unconfirmed => Err(ErrorCategory::SideEffectUnknown),
        };
    }
    // 只有首次接纳可以发布。派发前复核本代仍可用，成功后还须提交可验证的证据。
    let publication = check_active(attempt.context)
        .and_then(|()| ledger.ensure_available().map_err(ledger_category))
        .map_err(PublicationFailure::NotPublished)
        .and_then(|()| publish(key));
    match publication {
        Ok(()) => {}
        Err(PublicationFailure::Uncertain) => return Err(ErrorCategory::SideEffectUnknown),
        Err(PublicationFailure::NotPublished(category)) => {
            ledger
                .mark_unpublished(intent, target)
                .map_err(|_| ErrorCategory::SideEffectUnknown)?;
            return Err(category);
        }
    }
    let reference = driver
        .verify_effect(key)
        .map_err(|_| ErrorCategory::SideEffectUnknown)?
        .ok_or(ErrorCategory::SideEffectUnknown)?;
    ledger
        .confirm(intent, target, reference.as_str())
        .map_err(|_| ErrorCategory::SideEffectUnknown)?;
    Ok(DispatchOutcome::Confirmed(reference))
}

fn capability_request(
    capability: ApprovalCapability,
    context: &CallContext,
) -> Result<CapabilityRequest, ErrorCategory> {
    Ok(CapabilityRequest {
        request_id: context.request_id.to_string(),
        subject_id: context.subject_id.to_string(),
        session_id: context
            .session_id
            .as_ref()
            .ok_or(ErrorCategory::Validation)?
            .to_string(),
        turn_id: context
            .turn_id
            .as_ref()
            .ok_or(ErrorCategory::Validation)?
            .to_string(),
        plugin_id: capability.plugin_id,
        plugin_version: capability.plugin_version,
        capability: capability.capability,
        action: capability.action,
        parameter_digest: capability.parameter_digest,
        permissions: capability.permissions,
        risk: match capability.risk {
            ApprovalRisk::High => RiskLevel::High,
            ApprovalRisk::Critical => RiskLevel::Critical,
        },
        policy_version: capability.policy_version,
        now: std::time::SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|_| ErrorCategory::Unavailable)?
            .as_secs(),
    })
}

pub(super) fn check_active(context: &CallContext) -> Result<(), ErrorCategory> {
    if context.is_cancelled() {
        return Err(ErrorCategory::Cancelled);
    }
    if std::time::Instant::now() >= context.deadline {
        return Err(ErrorCategory::Timeout);
    }
    Ok(())
}

fn ledger_category(error: EffectLedgerError) -> ErrorCategory {
    match error {
        EffectLedgerError::Conflict => ErrorCategory::Conflict,
        EffectLedgerError::Unavailable => ErrorCategory::Unavailable,
    }
}
