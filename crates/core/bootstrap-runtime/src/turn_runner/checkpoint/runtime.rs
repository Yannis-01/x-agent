//! 组装当前授权绑定，并核对签名过的 Provider 与工具配置。

use crate::approval::{binding, binding_digest, risk};
use crate::mock_runtime::agent_loop::{
    ApprovalCapability, ApprovalRisk, KernelContext, TextProviderIdentity, TurnCheckpoint,
};
use authorization_and_approval_contracts::{
    ApprovalBindingRecord, ApprovalOverview, NewApprovalRequest,
};
use codeagent_plugin_authorization_and_approval::gateway::{CapabilityRequest, RiskLevel};
use core_contracts::ApprovalId;
use sha2::{Digest, Sha256};
use std::time::{SystemTime, UNIX_EPOCH};

use super::TurnRunnerError;

pub(in crate::turn_runner) struct RuntimeApproval {
    id: ApprovalId,
    capability: CapabilityRequest,
    digest: String,
    provider_binding: [u8; 32],
    expires_at: u64,
}

impl RuntimeApproval {
    pub(in crate::turn_runner) fn new(
        checkpoint: &TurnCheckpoint,
        context: &KernelContext,
        capability: ApprovalCapability,
        provider: TextProviderIdentity,
    ) -> Result<Self, TurnRunnerError> {
        let call = &context.call;
        if [
            capability.plugin_id.as_str(),
            capability.plugin_version.as_str(),
            capability.capability.as_str(),
            capability.action.as_str(),
            capability.policy_version.as_str(),
        ]
        .into_iter()
        .any(|part| !is_display_identifier(part))
            || capability.permissions.len() > 64
            || capability
                .permissions
                .iter()
                .any(|permission| !is_display_identifier(permission))
        {
            return Err(TurnRunnerError::ContextMismatch);
        }
        if capability.parameter_digest.len() != 64
            || !capability
                .parameter_digest
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        {
            return Err(TurnRunnerError::ContextMismatch);
        }
        let capability = CapabilityRequest {
            request_id: call.request_id.to_string(),
            subject_id: call.subject_id.to_string(),
            session_id: call
                .session_id
                .as_ref()
                .ok_or(TurnRunnerError::ContextMismatch)?
                .to_string(),
            turn_id: call
                .turn_id
                .as_ref()
                .ok_or(TurnRunnerError::ContextMismatch)?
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
            now: now()?,
        };
        let digest = binding_digest(&capability);
        let provider_binding = Sha256::digest(
            serde_json::json!([
                "codeagent.approval.runtime.v1",
                digest,
                provider.plugin_id,
                provider.plugin_version,
                hex::encode(provider.config_digest),
            ])
            .to_string(),
        )
        .into();
        let expires_at = checkpoint
            .approval_expiry_limit()
            .ok_or(TurnRunnerError::ContextMismatch)?
            .min(capability.now.saturating_add(300));
        Ok(Self {
            id: checkpoint.approval_id().clone(),
            capability,
            digest,
            provider_binding,
            expires_at,
        })
    }

    pub(in crate::turn_runner) fn seal(&self, checkpoint: &mut TurnCheckpoint) {
        checkpoint.bind_approval(self.provider_binding);
    }

    pub(super) fn renew_id(&mut self, id: ApprovalId) {
        self.id = id;
    }

    pub(in crate::turn_runner) fn require_matches(
        &self,
        checkpoint: &TurnCheckpoint,
    ) -> Result<(), TurnRunnerError> {
        if checkpoint.approval_id() != &self.id
            || checkpoint.approval_binding() != Some(self.provider_binding)
        {
            return Err(TurnRunnerError::ContextMismatch);
        }
        Ok(())
    }

    pub(super) fn binding(&self) -> ApprovalBindingRecord<'_> {
        binding(self.id.as_str(), &self.capability, &self.digest)
    }

    pub(super) fn request(&self) -> NewApprovalRequest<'_> {
        NewApprovalRequest {
            binding: self.binding(),
            plugin_id: &self.capability.plugin_id,
            parameter_digest: &self.capability.parameter_digest,
            risk: risk(self.capability.risk),
            policy_version: &self.capability.policy_version,
            expires_at: self.expires_at,
            overview: Some(ApprovalOverview {
                plugin_version: &self.capability.plugin_version,
                capability: &self.capability.capability,
                action: &self.capability.action,
                permissions: &self.capability.permissions,
            }),
        }
    }
}

fn is_display_identifier(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value.bytes().all(|byte| {
            byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-' | b':' | b'+')
        })
}

pub(super) fn now() -> Result<u64, TurnRunnerError> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .map_err(|_| TurnRunnerError::StateUnavailable)
}
