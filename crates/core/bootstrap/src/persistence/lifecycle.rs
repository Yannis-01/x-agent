pub(crate) use agent_runtime_contracts::services::TurnLifecycleService;
pub(crate) use codeagent_plugin_session_management::turn_storage::TurnLifecyclePlugin;
// 通过 Cordis 发布可信 Turn 原子提交端口，应用负责迁移计划与快照触发。

use super::{TurnPersistenceError, after_transition_snapshot, capture};
use crate::{ServerState, observability::turn_metrics};
use codeagent_plugin_agent_runtime::v1::application::TurnTransition;
use codeagent_plugin_session_management::storage::StorageError;
use core_contracts::{
    DurableTurnTransition, DurableTurnVersion, PublicModelError, TurnControlCommand,
    TurnControlReceipt, TurnLifecycleError, TurnLifecycleErrorKind,
};

#[cfg(test)]
use core_contracts::TurnLifecycleStore;
#[cfg(test)]
use std::sync::Arc;

#[cfg(test)]
#[path = "../../tests/unit/persistence/lifecycle/tests.rs"]
mod tests;

impl From<TurnLifecycleError> for TurnPersistenceError {
    fn from(error: TurnLifecycleError) -> Self {
        backend_storage_error(error).into()
    }
}

fn backend_storage_error(error: TurnLifecycleError) -> StorageError {
    let kind = error.kind();

    // SQLite 诊断沿用原始错误。替换后端的语义只取稳定类别，避免透出驱动详情。
    if let Some(original) = error
        .into_source()
        .and_then(|source| source.downcast::<StorageError>().ok())
    {
        return *original;
    }

    match kind {
        TurnLifecycleErrorKind::IdempotencyConflict => StorageError::DuplicateIdempotency,
        TurnLifecycleErrorKind::StateConflict => StorageError::TurnConflict,
        TurnLifecycleErrorKind::SessionRecoveryRequired => StorageError::SessionRecoveryRequired,
        TurnLifecycleErrorKind::WriteContention => StorageError::WriteContention,
        TurnLifecycleErrorKind::Unavailable => {
            StorageError::Recovery("Turn lifecycle service is unavailable".into())
        }
    }
}

pub(crate) fn has_pending_external_invocation(
    state: &ServerState,
    turn_id: &str,
    version: i64,
) -> Result<bool, StorageError> {
    match state.turn_lifecycle() {
        Some(backend) => backend
            .pending_external_invocation(turn_id, version)
            .map_err(backend_storage_error),
        None => Ok(false),
    }
}

pub(crate) fn retry_control(
    state: &ServerState,
    request: TurnControlCommand<'_>,
) -> Result<Option<TurnControlReceipt>, TurnPersistenceError> {
    let Some(backend) = state.turn_lifecycle() else {
        return Ok(None);
    };
    Ok(backend.find_control(request)?)
}

pub(crate) fn persist_control(
    state: &ServerState,
    request: TurnControlCommand<'_>,
    transition: &TurnTransition,
    promotion: Option<&TurnTransition>,
) -> Result<(), TurnPersistenceError> {
    let Some(backend) = state.turn_lifecycle() else {
        return Ok(());
    };
    backend.commit_control(
        request,
        durable_write(transition),
        promotion.map(durable_write),
    )?;
    // 已终态仍可创建控制回执，只有实际推进状态才统计终态。
    if transition.before.state != transition.after.state {
        turn_metrics::record_terminal(transition.after.state);
    }
    capture_snapshot(state, transition);
    Ok(())
}

pub(crate) fn persist_completion(
    state: &ServerState,
    transition: &TurnTransition,
    promotion: Option<&TurnTransition>,
    output_json: Option<&str>,
) -> Result<(), TurnPersistenceError> {
    let Some(backend) = state.turn_lifecycle() else {
        return Ok(());
    };
    backend.commit_completion(
        durable_write(transition),
        promotion.map(durable_write),
        output_json,
    )?;
    turn_metrics::record_terminal(transition.after.state);
    capture_snapshot(state, transition);
    Ok(())
}

pub(crate) fn persist_runtime_turn_state(
    state: &ServerState,
    transition: &TurnTransition,
    promotion: Option<&TurnTransition>,
    model_error: Option<PublicModelError>,
) -> Result<(), TurnPersistenceError> {
    let Some(backend) = state.turn_lifecycle() else {
        return Ok(());
    };
    let write = durable_write(transition);
    let promotion = promotion.map(durable_write);
    match model_error {
        Some(error) => backend.commit_model_failure(write, promotion, error)?,
        None => backend.commit_runtime_transition(write, promotion)?,
    }
    turn_metrics::record_terminal(transition.after.state);
    capture_snapshot(state, transition);
    Ok(())
}

fn capture_snapshot(state: &ServerState, transition: &TurnTransition) {
    if let Some(store) = state.storage.as_ref() {
        capture(after_transition_snapshot(store, transition));
    }
}

pub(crate) fn durable_write(transition: &TurnTransition) -> DurableTurnTransition<'_> {
    DurableTurnTransition {
        turn_id: transition.before.turn_id.as_str(),
        session_id: transition.before.session_id.as_str(),
        before: DurableTurnVersion {
            state: transition.before.state,
            version: transition.before.state_version,
        },
        after: DurableTurnVersion {
            state: transition.after.state,
            version: transition.after.state_version,
        },
    }
}
