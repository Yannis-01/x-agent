//! 读取持久执行上下文，对齐应用状态并领取执行权。

use super::TurnRunnerError;
use crate::ServerState;
use agent_runtime_contracts::{TurnContextReadError, TurnContextRequest};
use codeagent_plugin_agent_runtime::v1::agent_loop::{
    Budget, KernelRunError, KernelUsage, TextRetryBudget, TurnMachine,
};
use codeagent_plugin_session_management::storage::StorageError;
use core_contracts::{CallContext, ErrorCategory, TurnId, TurnState, WorkspaceId};
use tokio::sync::watch;

mod backend;
pub(crate) use backend::{TurnContextPlugin, TurnContextService};

pub(super) struct PreparedTurn {
    pub(super) machine: TurnMachine,
    pub(super) history: Vec<[String; 2]>,
    pub(super) input: String,
    pub(super) workspace: WorkspaceId,
    pub(super) retry_budget: Result<Option<TextRetryBudget>, KernelRunError>,
    pub(super) runtime: Option<codeagent_plugin_configuration_and_feature_flags::Runtime>,
}

pub(super) fn prepare_turn(
    state: &ServerState,
    turn_id: &TurnId,
    scope: &CallContext,
    scheduled: Option<(i64, watch::Receiver<bool>)>,
    max_context_bytes: usize,
) -> Result<PreparedTurn, TurnRunnerError> {
    let reader = state.turn_context().ok_or(TurnRunnerError::NoStorage)?;
    let request = TurnContextRequest {
        turn_id,
        session_id: scope.session_id.as_ref(),
        subject_id: &scope.subject_id,
        workspace_id: scope.workspace_id.as_ref(),
        expected_state_version: scheduled.as_ref().map(|(version, _)| *version),
        max_context_bytes,
    };
    let conversation = reader
        .read_context(request)
        .map_err(read_context_error)?
        .ok_or(TurnRunnerError::MissingInput)?;
    if request
        .expected_state_version
        .is_some_and(|version| version != conversation.state_version)
    {
        return Err(TurnRunnerError::NotActive);
    }
    let session_id = conversation.session_id;
    let workspace = conversation.workspace_id;
    if !request.matches_scope(
        session_id.as_str(),
        conversation.owner_id.as_str(),
        workspace.as_str(),
    ) {
        return Err(TurnRunnerError::ContextMismatch);
    }
    let retry_budget = parse_retry_budget(conversation.retry_budget_snapshot_json.as_deref());
    let runtime = conversation
        .effective_profile_json
        .as_deref()
        .map(|effective_json| {
            serde_json::from_str::<codeagent_plugin_configuration_and_feature_flags::Profile>(
                effective_json,
            )
            .map(|profile| profile.runtime)
            .map_err(|_| TurnRunnerError::ContextMismatch)
        })
        .transpose()?;

    // SQLite 锁已释放。应用锁和停机读取守卫只在取得租约前短暂持有。
    let app = state
        .lock_app()
        .map_err(|_| TurnRunnerError::StateUnavailable)?;
    let active = app
        .session(&session_id)
        .and_then(|session| session.active_turn())
        .filter(|turn| {
            &turn.turn_id == turn_id
                && turn.state == TurnState::Running
                && turn.state_version == conversation.state_version
        })
        .ok_or(TurnRunnerError::NotActive)?;
    let stopping = if let Some((_, shutdown)) = scheduled.as_ref() {
        if shutdown.has_changed().is_err() {
            return Err(TurnRunnerError::Shutdown);
        }
        Some(shutdown.borrow())
    } else {
        None
    };
    if stopping.as_ref().is_some_and(|signal| **signal) || reader.check_execution_health().is_err()
    {
        return Err(TurnRunnerError::Shutdown);
    }
    let machine = active
        .claim_execution()
        .ok_or(TurnRunnerError::AlreadyClaimed)?;
    drop(stopping);
    drop(app);

    Ok(PreparedTurn {
        machine,
        history: conversation.history,
        input: conversation.input,
        workspace,
        retry_budget,
        runtime,
    })
}

pub(crate) fn read_context_error(error: TurnContextReadError) -> TurnRunnerError {
    match error {
        TurnContextReadError::NotActive => TurnRunnerError::NotActive,
        TurnContextReadError::ContextMismatch => TurnRunnerError::ContextMismatch,
        TurnContextReadError::Unavailable => TurnRunnerError::NoStorage,
        // 保留 SQLite 的结构化故障，其他可信实现保留自己的错误来源。
        TurnContextReadError::Backend(source) => match source.downcast::<StorageError>() {
            Ok(storage) => TurnRunnerError::Storage(*storage),
            Err(source) => TurnRunnerError::ContextBackend(source),
        },
    }
}

fn parse_retry_budget(snapshot: Option<&str>) -> Result<Option<TextRetryBudget>, KernelRunError> {
    let Some(snapshot) = snapshot else {
        return Ok(None);
    };
    if let Ok(saved) = serde_json::from_str(snapshot) {
        return Ok(Some(TextRetryBudget::Recorded(saved)));
    }
    match serde_json::from_str::<Budget>(snapshot) {
        Ok(budget) => Ok(Some(TextRetryBudget::Legacy(budget))),
        Err(_)
            if serde_json::from_str::<serde_json::Map<String, serde_json::Value>>(snapshot)
                .is_ok_and(|object| object.is_empty()) =>
        {
            Ok(None)
        }
        Err(_) => Err(KernelRunError {
            category: ErrorCategory::Conflict,
            usage: KernelUsage::default(),
        }),
    }
}
