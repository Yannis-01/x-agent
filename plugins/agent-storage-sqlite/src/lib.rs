//! SQLite 持久化适配器。负责 WAL、外键约束、事务边界、事件序号、
//! 队列幂等和附件引用计数，不负责推进应用状态机。

mod cordis_plugin;
mod verified_events;
pub use agent_contracts::{EventRecord, RecoveryIssue, SessionRecovery, VerifiedEventPage};
pub use cordis_plugin::SqliteStoragePlugin;

use rusqlite::Connection;
use std::sync::{Arc, Mutex};
use thiserror::Error;

mod policy_audit;
pub use policy_audit::{AutomaticPolicyDecision, PolicyEvaluationAudit};
mod plugin_install_audit;
pub use plugin_install_audit::PluginInstallationAudit;

mod runtime_health;
pub use runtime_health::RuntimeStorageFault;
mod write_observation;
pub use write_observation::WriteTransactionOutcome;

/// 与应用层一致的单 Session 队列上限。
const QUEUE_LIMIT: i64 = 8;

#[derive(Debug, Error)]
pub enum StorageError {
    #[error("primary SQLite storage fault: {0:?}")]
    RuntimeFault(RuntimeStorageFault),
    #[error("sqlite error: {0}")]
    Sqlite(rusqlite::Error),
    #[error("SQLite migration failed: {0}")]
    Migration(#[source] Box<sqlx_core::migrate::MigrateError>),
    #[error("queue is full")]
    QueueFull,
    #[error("queue capacity must be within 1..=8")]
    InvalidQueueLimit,
    #[error("SQLite read connection limit must be within 1..=8")]
    InvalidReadConnectionLimit,
    #[error("SQLite reader could not bind to the original database file")]
    ReadDatabaseIdentity,
    #[error("SQLite read deadline elapsed")]
    ReadTimeout,
    #[error("idempotency key already exists")]
    DuplicateIdempotency,
    #[error("write conflict: {0}")]
    Conflict(String),
    #[error("SQLite business write lock is busy")]
    WriteContention,
    #[error("SQLite writer has an unsettled transaction")]
    UnsettledTransaction,
    #[error("persisted Turn or its execution slot changed")]
    TurnConflict,
    #[error("this Session requires recovery")]
    SessionRecoveryRequired,
    #[error("resource not found: {0}")]
    NotFound(String),
    #[error("storage mutex poisoned")]
    Poisoned,
    #[error("recovery validation failed: {0}")]
    Recovery(String),
}

impl From<rusqlite::Error> for StorageError {
    fn from(value: rusqlite::Error) -> Self {
        // SQLite 会把唯一约束和外键竞争报告为 constraint 错误。这里先转换成
        // 稳定的类型，传输层无需解析 SQL 错误字符串即可返回 conflict。
        if matches!(&value, rusqlite::Error::SqliteFailure(cause, _)
            if cause.code == rusqlite::ErrorCode::ConstraintViolation)
        {
            let message = value.to_string();
            if message.contains("idempotency_key") {
                return Self::DuplicateIdempotency;
            }
            return Self::Conflict(message);
        }
        Self::Sqlite(value)
    }
}

pub type StorageResult<T> = Result<T, StorageError>;

/// 线程安全地封装单写连接，确保序号分配和事务提交串行化。
#[derive(Clone)]
pub struct SqliteStore {
    runtime_health: Option<Arc<runtime_health::RuntimeHealth>>,
    // 先关闭空闲读连接，让最后一个写连接仍可完成 SQLite 的正常关闭。
    readers: Option<Arc<read_pool::ReadPool>>,
    connection: Arc<Mutex<Connection>>,
    snapshot_thresholds: snapshots::SnapshotThresholds,
    snapshot_commit_notifier: Option<Arc<snapshots::pending::SnapshotCommitNotifier>>,
    write_observer: Option<Arc<write_observation::WriteTransactionObserver>>,
    queue_limit: i64,
}

/// 追加事件后返回的 Session 序号和事件身份。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EventPosition {
    pub session_id: String,
    pub sequence: i64,
    pub event_id: String,
}

/// 客户端续订持久事件时使用的 Session 游标。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cursor {
    pub session_id: String,
    pub durable_sequence: i64,
}

/// 从 SQLite 读取的最新 Session 快照。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SnapshotRecord {
    pub snapshot_id: String,
    pub session_id: String,
    pub last_sequence: i64,
    pub snapshot_json: String,
    pub snapshot_digest: String,
    pub schema_version: String,
    pub created_at: String,
}

/// FTS5 返回的记忆检索结果，只暴露摘要和来源引用。
#[derive(Debug, Clone, PartialEq)]
pub struct MemorySearchResult {
    pub document_id: String,
    pub session_id: Option<String>,
    pub source_type: String,
    pub snippet: String,
    pub rank: f64,
}

/// 恢复扫描所处的阶段。应用层根据最终状态决定继续启动、暂停 Session
/// 或进入维护流程，存储层不自行推进 Turn 状态机。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecoveryState {
    SnapshotLoaded,
    EventsReplayed,
    InvocationChecked,
    Ready,
    RecoveryError,
}

/// 需要应用层决定 Resume、Retry、Reconcile 或 Suspended 的 Turn。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecoverableTurn {
    pub turn_id: String,
    pub session_id: String,
    pub state: String,
    pub state_version: i64,
    pub active_invocation_id: Option<String>,
}

/// 恢复扫描选中的快照标识和持久位置。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecoverySnapshotEvidence {
    pub snapshot_id: String,
    pub sequence: i64,
}

/// 一次数据库恢复扫描的结果。`Ready` 只表示 SQLite 结构、快照和持久
/// 事件通过存储层校验，不表示外部副作用已经完成对账。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecoveryReport {
    pub state: RecoveryState,
    pub sessions_checked: usize,
    pub last_sequence_by_session: Vec<(String, i64)>,
    pub last_snapshot_by_session: Vec<(String, RecoverySnapshotEvidence)>,
    pub recoverable_turns: Vec<RecoverableTurn>,
    pub issues: Vec<RecoveryIssue>,
}

// 存储 API 刻意贴近持久化设计中的表结构。写方法接收完整行字段，保证 SQL
// 只在本模块维护。输入结构体逐步补齐前，too_many_arguments 作为稳定边界记录。
mod admission;
mod approval_receipts;
mod attachment_gc;
mod audit_retention;
mod rate_limit_audit;
pub use rate_limit_audit::RateLimitRejectionAudit;
mod backup;
mod branch_fork;
mod checkpoints;
mod core;
mod device_tokens;
mod diagnostic_export;
mod domain;
mod events;
mod invocation_dispatch;
mod memory;
mod messages;
mod migration;
mod model_credentials;
mod notifications;
mod operator_maintenance;
mod plugin_admin_audit;
mod plugin_revocations;
mod plugin_state;
mod profile_snapshots;
mod provider_observation;
mod read_pool;
mod recovery;
mod recovery_evidence;
mod session_branch;
pub use recovery_evidence::RecoveryEvidence;
mod session_catalog;
mod session_create;
mod session_deletion;
mod session_deletion_fence;
mod session_export;
mod session_lifecycle;
mod session_recovery;
mod snapshots;
mod status_observation;
mod turn_lifecycle;
mod turn_restore;
mod turn_runtime;
mod turn_state;

pub use admission::{AdmissionOutcome, MessageTurnAdmission};
pub use agent_contracts::{SessionBranchCatalog, SessionBranchEntry};
pub use agent_contracts::{SessionChange, SessionCommand, SessionTransition};
pub use approval_receipts::{
    ApprovalBindingRecord, ApprovalDecisionRecord, ApprovalOverview, LinkedApprovalState,
    NewApprovalRequest, ReadyApproval, StoredApprovalBinding, StoredPendingApproval,
};
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub use attachment_gc::UnixAttachmentFiles;
#[cfg(windows)]
pub use attachment_gc::WindowsAttachmentFiles;
#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
pub use attachment_gc::{
    ArtifactDirectory, ArtifactPublicationError, create_private_managed_directory,
};
pub use attachment_gc::{
    AttachmentCleanupOutcome, AttachmentGcClaim, AttachmentGcRecoveryReport,
    AttachmentGcSweepReport,
};
pub use backup::{
    BackupError, BackupManifest, BackupMigration, BackupSession, BackupWindow, WalArchive,
    WalCaptureRecord, WalGeneration, WalSegment,
};
pub use checkpoints::{
    ApprovalRenewalCandidate, ApprovalRenewalCommand, ApprovalRenewalPage, ApprovalRenewalReceipt,
    StoredApprovalCheckpoint,
};
pub use device_tokens::{NewDeviceToken, StoredDevicePrincipal};
pub use events::{BackupEventPosition, MAX_EVENT_HEAD_BATCH, UncoveredEventTimes};
pub use invocation_dispatch::{
    ExternalInvocationIntent, ExternalInvocationKind, ExternalInvocationTarget,
    InvocationAdmission, ReconciliationCandidate,
};
pub use memory::MemoryScope;
pub use messages::CompletedOutput;
pub use model_credentials::ModelCredentialRotation;
pub use notifications::{
    BackupNotice, InboxNotification, NotificationAckReceipt, OwnerNotificationAck,
};
pub use operator_maintenance::{
    OperatorMaintenanceAction, OperatorMaintenanceCommand, OperatorMaintenancePhase,
    OperatorMaintenanceProof, OperatorMaintenanceReceipt, OperatorMaintenanceState,
};
pub use plugin_admin_audit::{
    PendingPluginAdmin, PluginAdminAdmission, PluginAdminIntent, PluginAdminMigrationEvidence,
    PluginAdminPublication, PluginAdminSelection,
};
pub use plugin_revocations::PluginRevocation;
pub use plugin_state::{
    MAX_PLUGIN_STATE_BYTES, PluginBusinessState, PluginPrivateState, PluginStateCall,
    PluginStateCallPlan, PluginStateMigration, PluginStateMigrationVerifier, PluginStatePin,
};
pub use profile_snapshots::{
    ProfileSnapshotCommit, ProfileSnapshotOperation, ProfileSnapshotWrite, StoredProfileSnapshot,
};
pub use provider_observation::{
    ProviderCallResult, ProviderCallStart, ProviderConfigBinding, ProviderTurnScope,
    StoredProviderConfigBinding,
};
pub use session_catalog::SessionCatalogEntry;
pub use session_create::SessionCreate;
pub use session_deletion::{
    SessionArtifact, SessionDeletion, SessionDeletionPreview, SessionDeletionReceipt,
    SqliteSessionDeletionStore,
};
pub use session_deletion_fence::{DeletedSessionDigests, SessionDeletionFence};
pub use session_export::{ExportAttachment, SessionExportAudit, SessionExportSnapshot};
pub use snapshots::{SessionSnapshotRead, SnapshotTrigger};
pub use status_observation::{QueueObservation, StorageObservation};
pub use turn_restore::RestoredTurnQueue;
pub use turn_state::{StoredTurn, StoredTurnExecution, TurnControl, TurnVersion, TurnWrite};

#[cfg(test)]
#[path = "../tests/unit/tests.rs"]
mod tests;
