//! Turn 生命周期提交的宿主侧编排。
//!
//! 纯映射与快照触发已归入会话管理插件。这里只保留组合根私有部分：
//! 从 `ServerState` 解析当前代次的 `TurnLifecycleStore`、记录终态指标，
//! 并在提交成功后触发阈值快照。
//!
//! 进一步迁移需要契约化两类能力：
//! 1. 中性的当前代次生命周期端口解析，替代 `ServerState::turn_lifecycle`；
//! 2. 提交后的终态观测与快照触发钩子，替代 `turn_metrics` 和宿主持有的存储句柄。

use super::TurnPersistenceError;
use crate::mock_runtime::application::TurnTransition;
use crate::{ServerState, observability::turn_metrics};
use codeagent_plugin_session_management::storage::StorageError;
use codeagent_plugin_session_management::turn_storage::{backend_storage_error, durable_write};
use core_contracts::{
    PublicModelError, TurnControlCommand, TurnControlReceipt, TurnLifecycleError,
};

impl From<TurnLifecycleError> for TurnPersistenceError {
    fn from(error: TurnLifecycleError) -> Self {
        backend_storage_error(error).into()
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
    if let Some(store) = state.storage.as_ref()
        && let Err(error) = store.capture_turn_transition_snapshot(transition)
    {
        tracing::warn!(
            turn_id = transition.after.turn_id.as_str(),
            "error.type" = super::storage_error_type(&error),
            "threshold snapshot capture failed after durable Turn transition"
        );
    }
}
