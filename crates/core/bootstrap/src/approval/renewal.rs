//! 过期审批命令的 HTTP 校验和调度器交接。
//!
//! 续跑命令 DTO、队列与幂等键校验由审批插件持有；组合根只保留 HTTP 边界、身份鉴别
//! 以及调度器错误到 HTTP 错误的映射。

use super::{ApprovalError, is_runtime_approval_id, require_operator};
use crate::mock_runtime::agent_loop::CheckpointSealKey;
use crate::{
    ServerState, TurnPersistenceError, turn_runner::TurnRunnerError, write_json::WriteJson,
};
use authorization_and_approval_contracts::ApprovalRenewalReceipt;
use axum::{
    Json,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use codeagent_plugin_authorization_and_approval::plugin::approval::renewal::{
    QueuedRenewal as PluginQueuedRenewal, RenewalQueue, RenewalSubmitError, valid_request_key,
};
pub(crate) use codeagent_plugin_authorization_and_approval::plugin::approval::renewal::{
    Renewal, RenewalInput,
};
use tokio::sync::mpsc;

mod candidates;
pub(crate) use candidates::{PATH as CANDIDATES_PATH, list as list_candidates};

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

pub(crate) async fn request(
    State(state): State<ServerState>,
    Path(previous_approval_id): Path<String>,
    headers: HeaderMap,
    WriteJson(input): WriteJson<RenewalInput>,
) -> Response {
    if let Err(error) = require_native_operator(&state, &headers) {
        return error.into_response();
    }
    if !is_runtime_approval_id(&previous_approval_id) {
        return ApprovalError::NotFound.into_response();
    }
    if !valid_request_key(&input.request_id)
        || !valid_request_key(&input.idempotency_key)
        || input.turn_state_version < 0
    {
        return ApprovalError::Validation("invalid approval renewal request", None).into_response();
    }
    let result = authorized_request(
        &state,
        Renewal {
            previous_approval_id,
            input,
        },
    )
    .await;
    match result {
        Ok(receipt) => (StatusCode::ACCEPTED, Json(receipt)).into_response(),
        Err(error) => error.into_response(),
    }
}

fn require_native_operator(state: &ServerState, headers: &HeaderMap) -> Result<(), ApprovalError> {
    if headers.contains_key(axum::http::header::ORIGIN)
        || headers
            .keys()
            .any(|name| name.as_str().starts_with("sec-fetch-"))
    {
        return Err(ApprovalError::Launcher(
            StatusCode::FORBIDDEN,
            "a native approval operator is required",
        ));
    }
    require_operator(state, headers)
}

async fn authorized_request(
    state: &ServerState,
    command: Renewal,
) -> Result<ApprovalRenewalReceipt, ApprovalError> {
    let owner = state.clone();
    let (command, receipt) = tokio::task::spawn_blocking(move || {
        let store = owner.runtime_approval().ok_or(ApprovalError::Unavailable)?;
        let receipt = store.replay_renewal(&command.as_record())?;
        Ok::<_, ApprovalError>((command, receipt))
    })
    .await
    .map_err(|_| ApprovalError::Unavailable)??;
    if let Some(receipt) = receipt {
        return Ok(receipt);
    }
    state.reapprovals.submit(command).await
}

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
            ApprovalError::write_outcome(error)
        }
        TurnRunnerError::Persistence(TurnPersistenceError::Application(_)) => {
            ApprovalError::Conflict
        }
        _ => ApprovalError::OutcomeUnknown,
    }
}
