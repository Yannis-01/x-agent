//! 恢复计划、动作和启动状态模型。

use crate::RecoveryIssue;
use crate::application::AppError;
use serde::Serialize;
use thiserror::Error;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum StartupState {
    Ready,
    Maintenance,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum RecoveryAction {
    Resume {
        turn_id: String,
        session_id: String,
        state_version: i64,
    },
    Reconcile {
        turn_id: String,
        session_id: String,
        state_version: i64,
    },
    AwaitApproval {
        turn_id: String,
        session_id: String,
        state_version: i64,
    },
    Suspend {
        turn_id: String,
        session_id: String,
        state_version: i64,
    },
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RecoveryPlan {
    pub state: StartupState,
    pub sessions_checked: usize,
    pub actions: Vec<RecoveryAction>,
    pub issues: Vec<RecoveryIssue>,
}

#[derive(Debug, Error)]
pub enum RecoveryError {
    #[error("recovery scan failed: {0}")]
    Storage(#[from] RecoveryStoreError),
    #[error("recovery action could not be applied: {0:?}")]
    Application(AppError),
    #[error("persisted turn state is invalid: {0}")]
    InvalidTurnState(String),
    #[error("recovery plan is invalid: {0}")]
    InvalidPlan(String),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RuntimeStorageFault {
    Corrupt,
    DiskFull,
    CriticalSchemaMissing,
}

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

pub struct RecoveryEvidence {
    pub report: RecoveryReport,
    pub unknown_side_effects: usize,
    pub unknown_side_effects_by_session: Vec<(String, usize)>,
}

#[derive(Debug, thiserror::Error)]
pub enum RecoveryStoreError {
    #[error("recovery validation failed: {0}")]
    Recovery(String),
    #[error("primary storage fault: {0:?}")]
    RuntimeFault(RuntimeStorageFault),
    #[error("recovery store failed: {0}")]
    Backend(#[source] Box<dyn std::error::Error + Send + Sync>),
}

pub trait RecoveryStore: Send + Sync + 'static {
    fn scan_recovery(&self, schema: &str) -> Result<RecoveryReport, RecoveryStoreError>;
    fn scan_recovery_evidence(&self, schema: &str) -> Result<RecoveryEvidence, RecoveryStoreError>;
    fn validate_turn_queue(&self) -> Result<(), RecoveryStoreError>;
    fn synchronize_session_recovery(
        &self,
        schema: &str,
    ) -> Result<RecoveryReport, RecoveryStoreError>;
    fn runtime_fault(&self) -> Option<RuntimeStorageFault>;
}

pub trait RecoveryTarget {
    /// 必须先校验全部动作，再在一个应用协调临界区内提交恢复批次。
    fn restore_batch(
        &mut self,
        plan: &RecoveryPlan,
        sessions: &[String],
    ) -> Result<usize, RecoveryError>;
}

pub trait RecoveryApplication: Send + Sync + 'static {
    fn is_active(&self) -> bool;
    fn restore_batch(
        &self,
        plan: &RecoveryPlan,
        sessions: &[String],
    ) -> Result<usize, RecoveryError>;
}
