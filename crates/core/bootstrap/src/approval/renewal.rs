//! 过期审批命令的 HTTP 校验和调度器交接。

use super::{ApprovalError, is_runtime_approval_id, require_operator};
use crate::{
    ServerState, TurnPersistenceError, turn_runner::TurnRunnerError, write_json::WriteJson,
};
use authorization_and_approval_contracts::{ApprovalRenewalCommand, ApprovalRenewalReceipt};
use axum::{
    Json,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use codeagent_plugin_agent_runtime::v1::agent_loop::CheckpointSealKey;
use serde::Deserialize;
use std::sync::{Arc, Mutex};
use tokio::sync::{mpsc, oneshot};

#[cfg(test)]
#[path = "../../tests/unit/approval/renewal/tests.rs"]
mod tests;

mod candidates;
pub(crate) use candidates::{PATH as CANDIDATES_PATH, list as list_candidates};

#[derive(Clone, Default)]
pub(crate) struct ReapprovalQueue(Arc<Mutex<Option<RenewalWorker>>>);

struct RenewalWorker {
    sender: mpsc::Sender<QueuedRenewal>,
    checkpoint_key: CheckpointSealKey,
}

impl ReapprovalQueue {
    /// 只交给持有当前 Provider 和门禁的调度器，未配置执行能力时明确拒绝。
    pub(crate) fn attach(&self, key: &CheckpointSealKey) -> Option<mpsc::Receiver<QueuedRenewal>> {
        let mut current = self.0.lock().ok()?;
        if current
            .as_ref()
            .is_some_and(|worker| !worker.sender.is_closed())
        {
            return None;
        }
        let (sender, receive) = mpsc::channel(8);
        *current = Some(RenewalWorker {
            sender,
            checkpoint_key: key.clone(),
        });
        Some(receive)
    }

    fn discovery_key(&self) -> Option<CheckpointSealKey> {
        self.0
            .lock()
            .ok()?
            .as_ref()
            .filter(|worker| !worker.sender.is_closed())
            .map(|worker| worker.checkpoint_key.clone())
    }

    async fn submit(&self, command: Renewal) -> Result<ApprovalRenewalReceipt, ApprovalError> {
        let (reply, response) = oneshot::channel();
        let sender = self
            .0
            .lock()
            .map_err(|_| ApprovalError::Unavailable)?
            .as_ref()
            .map(|worker| worker.sender.clone())
            .ok_or(ApprovalError::Unavailable)?;
        sender
            .try_send(QueuedRenewal { command, reply })
            .map_err(|_| ApprovalError::Unavailable)?;
        response
            .await
            // 调度器已经取走命令时，通道断开不能证明续期未写入。
            .map_err(|_| ApprovalError::OutcomeUnknown)?
            .map_err(renewal_error)
    }
}

pub(crate) struct QueuedRenewal {
    pub(crate) command: Renewal,
    pub(crate) reply: oneshot::Sender<Result<ApprovalRenewalReceipt, TurnRunnerError>>,
}

pub(crate) struct Renewal {
    previous_approval_id: String,
    input: RenewalInput,
}

impl Renewal {
    pub(crate) fn as_record(&self) -> ApprovalRenewalCommand<'_> {
        ApprovalRenewalCommand {
            previous_approval_id: &self.previous_approval_id,
            request_id: &self.input.request_id,
            idempotency_key: &self.input.idempotency_key,
            suspended_version: self.input.turn_state_version,
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RenewalInput {
    request_id: String,
    idempotency_key: String,
    turn_state_version: i64,
}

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

fn valid_request_key(value: &str) -> bool {
    !value.is_empty() && value.len() <= 128 && value.bytes().all(|byte| byte.is_ascii_graphic())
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
