//! 按已选审批代次原子提交签名检查点与等待、续跑领域事实。

use super::TurnRunnerError;
use crate::{
    ServerState, TurnPersistenceError,
    persistence::{SNAPSHOT_SCHEMA_VERSION, durable_write},
};
use authorization_and_approval_contracts::RuntimeApprovalStore;
use codeagent_plugin_agent_runtime::v1::agent_loop::{
    CheckpointSealKey, KernelContext, TurnCheckpoint, TurnMachine,
};
use codeagent_plugin_agent_runtime::v1::application::TurnSnapshot;
use core_contracts::{ApprovalId, TurnId, TurnState, WorkspaceId};
use tokio::sync::watch;

mod renewal;
pub(super) mod runtime;
use runtime::{RuntimeApproval, now};

pub(super) fn persist_waiting(
    state: &ServerState,
    turn_id: &TurnId,
    version: i64,
    model_step: u32,
    checkpoint: TurnCheckpoint,
    key: &CheckpointSealKey,
    authorization: Option<&RuntimeApproval>,
) -> Result<(TurnSnapshot, TurnCheckpoint), TurnRunnerError> {
    let sealed_json = checkpoint
        .encode(key)
        .map_err(TurnRunnerError::Checkpoint)?;
    let store = selected_store(state)?;
    let mut app = state
        .lock_app()
        .map_err(|_| TurnRunnerError::StateUnavailable)?;
    let waiting =
        app.transition_turn_with(turn_id, version, TurnState::WaitingApproval, |change, _| {
            let transition = durable_write(change);
            store
                .commit_waiting(
                    transition,
                    model_step,
                    &sealed_json,
                    authorization.map(RuntimeApproval::request),
                )
                .map_err(TurnRunnerError::CheckpointStorage)
        })?;
    if authorization.is_some()
        && let Some(active) = app
            .session(&waiting.session_id)
            .and_then(|session| session.active_turn())
    {
        active.release_waiting_execution();
    }
    drop(app);
    capture_snapshot(store, &waiting);
    Ok((waiting, checkpoint))
}

pub(super) struct ResumeRequest {
    pub(super) state: ServerState,
    pub(super) turn_id: TurnId,
    pub(super) approval_id: ApprovalId,
    pub(super) waiting_version: i64,
    pub(super) context: KernelContext,
    pub(super) key: CheckpointSealKey,
    pub(super) original: Option<(TurnMachine, TurnCheckpoint)>,
    pub(super) authorization: Option<RuntimeApproval>,
    pub(super) shutdown: Option<watch::Receiver<bool>>,
}

pub(super) fn consume_checked(
    request: ResumeRequest,
) -> Result<(TurnMachine, TurnCheckpoint, KernelContext), TurnRunnerError> {
    let ResumeRequest {
        state,
        turn_id,
        approval_id,
        waiting_version,
        mut context,
        key,
        original,
        authorization,
        shutdown,
    } = request;
    let store = selected_store(&state)?;
    let record = store
        .checkpoint(turn_id.as_str(), waiting_version)
        .map_err(TurnRunnerError::CheckpointStorage)?
        .ok_or(TurnRunnerError::NotActive)?;
    let call = &mut context.call;
    if call.turn_id.as_ref() != Some(&turn_id)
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
    let decoded =
        TurnCheckpoint::decode(&key, &record.sealed_json).map_err(TurnRunnerError::Checkpoint)?;
    if decoded.approval_id() != &approval_id {
        return Err(TurnRunnerError::ContextMismatch);
    }
    match (&authorization, decoded.approval_binding()) {
        (Some(approval), Some(_)) => approval.require_matches(&decoded)?,
        (None, None) => {}
        _ => return Err(TurnRunnerError::ContextMismatch),
    }

    let mut app = state
        .lock_app()
        .map_err(|_| TurnRunnerError::StateUnavailable)?;
    if shutdown
        .as_ref()
        .is_some_and(|signal| *signal.borrow() || signal.has_changed().is_err())
    {
        return Err(TurnRunnerError::Shutdown);
    }
    let session_id = record.session_id.as_str().into();
    let active = app
        .session(&session_id)
        .and_then(|session| session.active_turn())
        .filter(|turn| turn.turn_id == turn_id && turn.state == TurnState::WaitingApproval)
        .ok_or(TurnRunnerError::NotActive)?;
    if active.has_execution_claim() != original.is_some() {
        return Err(TurnRunnerError::AlreadyClaimed);
    }
    decoded
        .validate_waiting(active, &context)
        .map_err(TurnRunnerError::Checkpoint)?;
    if let Some((machine, checkpoint)) = &original {
        // 同一进程继续使用原单调时限，SQLite 的壁钟映射仅供重启路径。
        checkpoint
            .validate_waiting(machine, &context)
            .map_err(TurnRunnerError::Checkpoint)?;
    }
    let decision_time = match authorization {
        Some(_) => now()?,
        None => 0,
    };
    let resumed = app.transition_turn_with(
        &turn_id,
        waiting_version,
        TurnState::Running,
        |change, _| {
            let transition = durable_write(change);
            store
                .consume_checkpoint(
                    transition,
                    &record,
                    authorization
                        .as_ref()
                        .map(|approval| (approval.binding(), decision_time)),
                )
                .map_err(TurnRunnerError::CheckpointStorage)
        },
    )?;
    // 重启后的内存视图没有原执行租约，在释放应用状态锁之前独占它。
    let (mut machine, checkpoint) = match original {
        Some(original) => original,
        None => {
            let machine = app
                .session(&session_id)
                .and_then(|session| session.active_turn())
                .and_then(TurnMachine::claim_execution)
                .ok_or(TurnRunnerError::AlreadyClaimed)?;
            (machine, decoded)
        }
    };
    machine.state = resumed.state;
    machine.state_version = resumed.state_version;
    drop(app);
    capture_snapshot(store, &resumed);
    Ok((machine, checkpoint, context))
}

pub(crate) fn selected_store(
    state: &ServerState,
) -> Result<&dyn RuntimeApprovalStore, TurnRunnerError> {
    state
        .runtime_approval()
        .ok_or(TurnRunnerError::CheckpointStorage(
            authorization_and_approval_contracts::RuntimeApprovalStoreError::Unavailable,
        ))
}

pub(crate) fn capture_snapshot(store: &dyn RuntimeApprovalStore, turn: &TurnSnapshot) {
    if let Err(error) = store.after_checkpoint_transition(
        turn.session_id.as_str(),
        &format!("{}:snapshot:{}", turn.turn_id, turn.state_version),
        SNAPSHOT_SCHEMA_VERSION,
    ) {
        tracing::warn!(%error, "threshold snapshot capture failed after approval transition");
    }
}

impl From<codeagent_plugin_agent_runtime::v1::application::AppError> for TurnRunnerError {
    fn from(error: codeagent_plugin_agent_runtime::v1::application::AppError) -> Self {
        Self::Persistence(TurnPersistenceError::from(error))
    }
}
