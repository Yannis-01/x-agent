//! Turn 恢复扫描摘要与启动同步。
//!
//! 只依赖存储接口与恢复契约；把扫描结果压缩为宿主诊断所需的计数，
//! 并在进入应用协调器前完成队列校验和会话恢复同步。

use crate::storage::{RecoveryReport, RecoveryState, SqliteStore, StorageError, StorageResult};
use core_contracts::TurnState;

use super::SNAPSHOT_SCHEMA_VERSION;

/// 启动扫描的只读摘要；字段保持序列化形状不变。
#[derive(Clone, Copy, Debug, serde::Serialize)]
pub struct RecoverySummary {
    sessions_checked: usize,
    recoverable_turns: usize,
    issue_count: usize,
}

/// 按固定顺序校验 Turn 队列并同步会话恢复状态，再汇总扫描结果。
pub fn synchronize_startup_recovery(store: &SqliteStore) -> StorageResult<RecoverySummary> {
    store.validate_turn_queue()?;
    summarize_recovery_scan(store.synchronize_session_recovery(SNAPSHOT_SCHEMA_VERSION)?)
}

/// 只读扫描，不写入恢复事件或 Turn 状态。
pub fn validate_recovery_scan(store: &SqliteStore) -> StorageResult<RecoverySummary> {
    summarize_recovery_scan(store.scan_recovery(SNAPSHOT_SCHEMA_VERSION)?)
}

/// 非 Ready 状态视为需要维护，保留原始错误类别。
pub fn summarize_recovery_scan(report: RecoveryReport) -> StorageResult<RecoverySummary> {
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

/// 把持久队列中的状态名转换为应用层状态；中间态和未知状态不能直接恢复。
pub fn restored_turn_state(state: &str) -> StorageResult<TurnState> {
    match state {
        "Admitted" => Ok(TurnState::Admitted),
        "Running" => Ok(TurnState::Running),
        "WaitingApproval" => Ok(TurnState::WaitingApproval),
        "Suspended" => Ok(TurnState::Suspended),
        "Reconcile" => Ok(TurnState::Reconcile),
        "Completed" => Ok(TurnState::Completed),
        "Cancelled" => Ok(TurnState::Cancelled),
        "Failed" => Ok(TurnState::Failed),
        _ => Err(StorageError::Recovery("unknown restored Turn state".into())),
    }
}

#[cfg(test)]
#[path = "../../tests/unit/turn_storage/recovery/tests.rs"]
mod tests;
