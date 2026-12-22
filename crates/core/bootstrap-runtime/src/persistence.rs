//! Turn 持久化的宿主侧编排入口。
//!
//! 纯逻辑（契约迁移映射、接纳计划、阈值快照、恢复扫描摘要与启动同步）已归入
//! 会话管理插件的 `turn_storage`。组合根只保留应用协调：解析当前代次的服务、
//! 记录终态指标，以及把恢复出的队列灌入宿主应用状态。
//!
//! 保留部分的迁移接口见 `lifecycle` 与 `restore` 的模块注释。

use crate::mock_runtime::application::AppError;
use codeagent_plugin_session_management::storage::StorageError;

mod lifecycle;
mod restore;

pub(crate) use agent_runtime_contracts::services::TurnLifecycleService;
pub use codeagent_plugin_session_management::turn_storage::SNAPSHOT_SCHEMA_VERSION;
pub(crate) use codeagent_plugin_session_management::turn_storage::{
    RecoverySummary, TurnLifecyclePlugin, durable_write, summarize_recovery_scan,
    validate_recovery_scan,
};

pub(crate) use lifecycle::{
    has_pending_external_invocation, persist_completion, persist_control,
    persist_runtime_turn_state, retry_control,
};

pub(crate) use restore::{app_from_restored_queue, restore_app};

/// 驱动错误和恢复详情可能带有 SQL、文件路径或业务数据，只记录类别。
pub(crate) fn storage_error_type(error: &StorageError) -> &'static str {
    match error {
        StorageError::RuntimeFault(_) => "runtime_fault",
        StorageError::Sqlite(_) => "sqlite",
        StorageError::Migration(_) => "migration",
        StorageError::QueueFull => "queue_full",
        StorageError::InvalidQueueLimit | StorageError::InvalidReadConnectionLimit => {
            "invalid_limit"
        }
        StorageError::ReadDatabaseIdentity => "read_database_identity",
        StorageError::ReadTimeout => "read_timeout",
        StorageError::DuplicateIdempotency => "duplicate_idempotency",
        StorageError::Conflict(_) | StorageError::TurnConflict => "conflict",
        StorageError::WriteContention => "write_contention",
        StorageError::UnsettledTransaction => "unsettled_transaction",
        StorageError::SessionRecoveryRequired => "session_recovery_required",
        StorageError::SseSourceOutOfOrder => "sse_source_out_of_order",
        StorageError::NotFound(_) => "not_found",
        StorageError::Poisoned => "poisoned",
        StorageError::Recovery(_) => "recovery",
    }
}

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
