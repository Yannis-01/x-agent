//! 组装当前授权绑定，并核对签名过的 Provider 与工具配置。

use crate::{
    ServerState,
    approval::{binding, binding_digest, is_runtime_approval_id, risk},
    observability::turn_metrics,
    persistence::durable_write,
};
use authorization_and_approval_contracts::{
    ApprovalBindingRecord, ApprovalOverview, LinkedApprovalState, NewApprovalRequest,
    RuntimeApprovalBinding, StoredApprovalCheckpoint,
};
use codeagent_plugin_agent_runtime::v1::agent_loop::{
    ApprovalCapability, ApprovalRisk, CheckpointSealKey, KernelContext, TextProviderIdentity,
    TurnCheckpoint, WaitingCheckpointBinding,
};
use codeagent_plugin_agent_runtime::v1::application::{TurnSnapshot, TurnTransition};
use codeagent_plugin_authorization_and_approval::gateway::{CapabilityRequest, RiskLevel};
use core_contracts::{ApprovalId, TurnId, TurnState, WorkspaceId};
use sha2::{Digest, Sha256};
use std::time::{SystemTime, UNIX_EPOCH};

use super::{TurnRunnerError, capture_snapshot, selected_store};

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

pub(in crate::turn_runner) struct ResolvedCheckpoint {
    pub(in crate::turn_runner) checkpoint: Option<TurnCheckpoint>,
    pub(super) record: StoredApprovalCheckpoint,
    pub(super) binding: RuntimeApprovalBinding,
}

impl ResolvedCheckpoint {
    pub(in crate::turn_runner) fn load(
        state: &ServerState,
        turn_id: &TurnId,
        waiting_version: i64,
        key: &CheckpointSealKey,
        closing: bool,
    ) -> Result<Self, TurnRunnerError> {
        let store = selected_store(state)?;
        let record = store
            .checkpoint(turn_id.as_str(), waiting_version)
            .map_err(TurnRunnerError::CheckpointStorage)?
            .ok_or(TurnRunnerError::NotActive)?;
        let (id, checkpoint) = if closing {
            let id = TurnCheckpoint::waiting_runtime_approval_id(
                key,
                &record.sealed_json,
                WaitingCheckpointBinding {
                    turn_id: &record.turn_id,
                    session_id: &record.session_id,
                    workspace_id: &record.workspace_id,
                    subject_id: &record.owner_id,
                    waiting_version,
                },
            )
            .map_err(TurnRunnerError::Checkpoint)?;
            (id, None)
        } else {
            let checkpoint = TurnCheckpoint::decode(key, &record.sealed_json)
                .map_err(TurnRunnerError::Checkpoint)?;
            if checkpoint.approval_binding().is_none() {
                return Err(TurnRunnerError::ContextMismatch);
            }
            (checkpoint.approval_id().clone(), Some(checkpoint))
        };
        if !is_runtime_approval_id(id.as_str()) {
            return Err(TurnRunnerError::ContextMismatch);
        }
        let binding = store
            .binding(id.as_str())
            .map_err(TurnRunnerError::CheckpointStorage)?
            .ok_or(TurnRunnerError::NotActive)?;
        Ok(Self {
            checkpoint,
            binding,
            record,
        })
    }

    pub(in crate::turn_runner) fn scope(
        &self,
        context: &mut KernelContext,
    ) -> Result<(), TurnRunnerError> {
        let record = &self.record;
        let call = &mut context.call;
        if call.turn_id.as_ref().map(|id| id.as_str()) != Some(record.turn_id.as_str())
            || call.session_id.as_ref().map(|id| id.as_str()) != Some(record.session_id.as_str())
            || call.subject_id.as_str() != record.owner_id
            || call
                .workspace_id
                .as_ref()
                .is_some_and(|id| id.as_str() != record.workspace_id)
        {
            return Err(TurnRunnerError::ContextMismatch);
        }
        call.workspace_id = Some(WorkspaceId::from(record.workspace_id.as_str()));
        Ok(())
    }

    pub(in crate::turn_runner) fn close(
        self,
        state: &ServerState,
        disposition: LinkedApprovalState,
    ) -> Result<TurnSnapshot, TurnRunnerError> {
        let store = selected_store(state)?;
        let mut app = state
            .lock_app()
            .map_err(|_| TurnRunnerError::StateUnavailable)?;
        let turn_id = TurnId::from(self.record.turn_id.as_str());
        let close = |change: &TurnTransition, promotion: Option<&TurnTransition>| {
            store
                .close_checkpoint(
                    durable_write(change),
                    &self.record,
                    self.binding.as_record(),
                    disposition,
                    promotion.map(durable_write),
                )
                .map_err(TurnRunnerError::CheckpointStorage)
        };
        let result = if disposition == LinkedApprovalState::Expired {
            app.transition_turn_with(
                &turn_id,
                self.record.waiting_version,
                TurnState::Suspended,
                close,
            )
        } else {
            app.cancel_turn_with(&turn_id, self.record.waiting_version, close)
        }?;
        drop(app);
        turn_metrics::record_terminal(result.state);
        capture_snapshot(store, &result);
        Ok(result)
    }
}
