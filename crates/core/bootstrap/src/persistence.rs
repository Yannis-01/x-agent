//! Server 与 SQLite 的持久化辅助。
//!
//! 路由处理器只负责请求和响应映射，Session/Turn 的存储装配集中在这里。

use codeagent_plugin_agent_runtime_v2::v1::application::{AppError, TurnTransition};
use codeagent_plugin_session_management::storage::{SnapshotTrigger, SqliteStore, StorageError};

mod lifecycle;
mod restore;

pub(crate) use lifecycle::{
    TurnLifecyclePlugin, TurnLifecycleService, durable_write, has_pending_external_invocation,
    persist_completion, persist_control, persist_runtime_turn_state, retry_control,
};

pub(crate) use restore::{
    RecoverySummary, app_from_restored_queue, restore_app, summarize_recovery_scan,
    validate_recovery_scan,
};

pub(crate) const SNAPSHOT_SCHEMA_VERSION: &str = "v1";

#[derive(Debug)]
pub enum TurnPersistenceError {
    Application(AppError),
    Storage(StorageError),
}

impl From<AppError> for TurnPersistenceError {
    fn from(error: AppError) -> Self {
        Self::Application(error)
    }
}

impl From<StorageError> for TurnPersistenceError {
    fn from(error: StorageError) -> Self {
        match error {
            StorageError::DuplicateIdempotency => Self::Application(AppError::IdempotencyConflict),
            StorageError::QueueFull => Self::Application(AppError::QueueFull),
            _ => Self::Storage(error),
        }
    }
}

fn after_transition_snapshot(
    store: &SqliteStore,
    transition: &TurnTransition,
) -> Result<(), StorageError> {
    let now = store.current_utc_timestamp()?;
    snapshot_for(
        store,
        transition.after.session_id.as_str(),
        &format!(
            "{}:snapshot:{}",
            transition.after.turn_id, transition.after.state_version
        ),
        &now,
    )
}

pub(crate) fn snapshot_for(
    store: &SqliteStore,
    session: &str,
    snapshot_id: &str,
    now: &str,
) -> Result<(), StorageError> {
    if store.has_snapshot_commit_notifier() {
        return Ok(());
    }
    store.capture_snapshot(
        session,
        snapshot_id,
        SNAPSHOT_SCHEMA_VERSION,
        SnapshotTrigger::Threshold,
        now,
    )?;
    Ok(())
}

fn capture(result: Result<(), StorageError>) {
    if let Err(error) = result {
        tracing::warn!(%error, "threshold snapshot capture failed after durable Turn transition");
    }
}
