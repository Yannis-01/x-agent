//! 从已验证的 SQLite 事实重建应用协调器。

use super::SNAPSHOT_SCHEMA_VERSION;
use codeagent_plugin_agent_runtime_v2::v1::application::AppState;
use codeagent_plugin_agent_runtime_v2::v1::recovery::RecoveryCoordinator;
use codeagent_plugin_session_management::storage::{
    RecoveryState, RestoredTurnQueue, SqliteStore, StorageError,
};
use core_contracts::TurnState;

pub(crate) fn restore_app(store: &SqliteStore) -> Result<AppState, StorageError> {
    synchronize_startup_recovery(store)?;
    app_from_restored_queue(store.queue_limit(), store.restore_turn_queue()?)
}

/// 仅保留扫描统计。诊断无需再次读取 Session 或恢复事件。
#[derive(Clone, Copy, serde::Serialize)]
pub(crate) struct RecoverySummary {
    sessions_checked: usize,
    recoverable_turns: usize,
    issue_count: usize,
}

pub(crate) fn validate_recovery_scan(store: &SqliteStore) -> Result<RecoverySummary, StorageError> {
    summarize_recovery_scan(store.scan_recovery(SNAPSHOT_SCHEMA_VERSION)?)
}

fn synchronize_startup_recovery(store: &SqliteStore) -> Result<RecoverySummary, StorageError> {
    let coordinator = RecoveryCoordinator::new(SNAPSHOT_SCHEMA_VERSION);
    summarize_recovery_scan(coordinator.synchronize_startup(store)?)
}

pub(crate) fn summarize_recovery_scan(
    report: codeagent_plugin_session_management::storage::RecoveryReport,
) -> Result<RecoverySummary, StorageError> {
    if report.state != RecoveryState::Ready {
        return Err(StorageError::Recovery(
            "startup requires maintenance".into(),
        ));
    }
    Ok(RecoverySummary {
        sessions_checked: report.sessions_checked,
        recoverable_turns: report.recoverable_turns.len(),
        issue_count: report.issues.len(),
    })
}

pub(crate) fn app_from_restored_queue(
    queue_limit: usize,
    (sessions, turns): RestoredTurnQueue,
) -> Result<AppState, StorageError> {
    let mut app =
        AppState::with_queue_limit(queue_limit).map_err(|_| StorageError::InvalidQueueLimit)?;
    for session in sessions {
        app.restore_session(session.into());
    }
    for turn in turns {
        let state = match turn.state.as_str() {
            "Admitted" => TurnState::Admitted,
            "Running" => TurnState::Running,
            "WaitingApproval" => TurnState::WaitingApproval,
            "Suspended" => TurnState::Suspended,
            "Reconcile" => TurnState::Reconcile,
            "Completed" => TurnState::Completed,
            "Cancelled" => TurnState::Cancelled,
            "Failed" => TurnState::Failed,
            _ => return Err(StorageError::Recovery("unknown restored Turn state".into())),
        };
        app.restore_turn(
            turn.session_id.into(),
            turn.turn_id.into(),
            state,
            turn.state_version,
        )
        .map_err(|error| StorageError::Recovery(format!("restore application Turn: {error:?}")))?;
    }
    Ok(app)
}
