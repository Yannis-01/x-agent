//! 恢复计划、动作和启动状态模型。

use agent_app::AppError;
use agent_storage_sqlite::{RecoveryIssue, StorageError};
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
    Storage(#[from] StorageError),
    #[error("recovery action could not be applied: {0:?}")]
    Application(AppError),
    #[error("persisted turn state is invalid: {0}")]
    InvalidTurnState(String),
    #[error("recovery plan is invalid: {0}")]
    InvalidPlan(String),
}
