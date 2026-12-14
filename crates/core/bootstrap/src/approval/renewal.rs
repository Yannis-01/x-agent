//! 审批续期的宿主适配：可信身份、密封检查点验签和调度器交接。

use super::{ApprovalError, StandaloneApprovalBackend, require_operator};
use crate::mock_runtime::agent_loop::CheckpointSealKey;
use crate::{
    ServerState, TurnPersistenceError, turn_runner::TurnRunnerError, write_json::WriteJson,
};
use authorization_and_approval_contracts::ApprovalRenewalReceipt;
use axum::http::HeaderMap;
#[cfg(test)]
use axum::{http::StatusCode, response::IntoResponse};
use codeagent_plugin_authorization_and_approval::plugin::approval::renewal::{
    QueuedRenewal as PluginQueuedRenewal, RenewalQueue, RenewalSubmitError,
};
pub(crate) use codeagent_plugin_authorization_and_approval::plugin::approval::renewal::{
    Renewal, RenewalInput,
};
use tokio::sync::mpsc;

pub(crate) use codeagent_plugin_authorization_and_approval::CANDIDATES_PATH;

pub(crate) type QueuedRenewal = PluginQueuedRenewal<TurnRunnerError>;

/// 组合根保留调度器错误到 HTTP 错误的映射；队列实现属于审批插件。
#[derive(Clone, Default)]
pub(crate) struct ReapprovalQueue(RenewalQueue<CheckpointSealKey, TurnRunnerError>);

impl ReapprovalQueue {
    /// 只交给持有当前 Provider 和门禁的调度器，未配置执行能力时明确拒绝。
    pub(crate) fn attach(&self, key: &CheckpointSealKey) -> Option<mpsc::Receiver<QueuedRenewal>> {
        self.0.attach(key)
    }

    fn discovery_key(&self) -> Option<CheckpointSealKey> {
        self.0.discovery_key()
    }

    async fn submit(&self, command: Renewal) -> Result<ApprovalRenewalReceipt, ApprovalError> {
        self.0.submit(command).await.map_err(|error| match error {
            RenewalSubmitError::Unavailable => ApprovalError::Unavailable,
            RenewalSubmitError::OutcomeUnknown => ApprovalError::OutcomeUnknown,
            RenewalSubmitError::Worker(error) => renewal_error(error),
        })
    }
}

#[cfg(test)]
#[path = "../../tests/unit/approval/renewal/tests.rs"]
mod tests;

fn renewal_error(error: TurnRunnerError) -> ApprovalError {
    match error {
        // 工厂在领取续期前拒绝请求，同一幂等键可以安全重试。
        TurnRunnerError::KernelUnavailable => ApprovalError::Unavailable,
        TurnRunnerError::NotActive
        | TurnRunnerError::AlreadyClaimed
        | TurnRunnerError::ContextMismatch
        | TurnRunnerError::Checkpoint(_) => ApprovalError::Conflict,
        TurnRunnerError::CheckpointStorage(error) => error.into(),
        TurnRunnerError::Storage(error)
        | TurnRunnerError::Persistence(TurnPersistenceError::Storage(error)) => {
            match storage_error(error) {
                ApprovalError::Unavailable => ApprovalError::OutcomeUnknown,
                known => known,
            }
        }
        TurnRunnerError::Persistence(TurnPersistenceError::Application(_)) => {
            ApprovalError::Conflict
        }
        _ => ApprovalError::OutcomeUnknown,
    }
}

impl codeagent_plugin_authorization_and_approval::RenewalHttpBackend for StandaloneApprovalBackend {
    fn require_operator(&self, headers: &HeaderMap) -> Result<(), ApprovalError> {
        require_operator(&self.0, headers)
    }

    fn candidate_verifier(
        &self,
    ) -> Option<
        impl FnMut(&str, &authorization_and_approval_contracts::StoredApprovalCheckpoint) -> bool
        + Send
        + 'static,
    > {
        use crate::mock_runtime::agent_loop::{TurnCheckpoint, WaitingCheckpointBinding};
        let key = self.0.reapprovals.discovery_key()?;
        Some(move |id: &str, checkpoint: &authorization_and_approval_contracts::StoredApprovalCheckpoint| {
            TurnCheckpoint::validate_renewal_candidate(
                &key,
                &checkpoint.sealed_json,
                WaitingCheckpointBinding {
                    turn_id: &checkpoint.turn_id,
                    session_id: &checkpoint.session_id,
                    workspace_id: &checkpoint.workspace_id,
                    subject_id: &checkpoint.owner_id,
                    waiting_version: checkpoint.waiting_version,
                },
                id,
            ).is_ok()
        })
    }

    async fn submit_renewal(
        &self,
        command: Renewal,
    ) -> Result<ApprovalRenewalReceipt, ApprovalError> {
        self.0.reapprovals.submit(command).await
    }
}

impl From<WriteJson<RenewalInput>> for RenewalInput {
    fn from(value: WriteJson<RenewalInput>) -> Self {
        value.0
    }
}

pub(crate) fn routes(state: ServerState) -> agent_plugin_http::HostRoutes<ServerState> {
    codeagent_plugin_authorization_and_approval::renewal_routes::<_, WriteJson<RenewalInput>>(
        std::sync::Arc::new(StandaloneApprovalBackend(state)),
    )
    .with_state(())
}

fn storage_error(
    error: codeagent_plugin_session_management::storage::StorageError,
) -> ApprovalError {
    use codeagent_plugin_session_management::storage::StorageError;
    match error {
        StorageError::NotFound(_) => ApprovalError::NotFound,
        StorageError::TurnConflict | StorageError::DuplicateIdempotency => ApprovalError::Conflict,
        StorageError::SessionRecoveryRequired => ApprovalError::SessionRecoveryRequired,
        StorageError::WriteContention => ApprovalError::WriteContention,
        _ => ApprovalError::Unavailable,
    }
}
