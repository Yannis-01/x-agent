//! 执行结果、等待审批句柄和应用调度错误。

use crate::{ServerState, TurnPersistenceError};
use codeagent_plugin_agent_runtime::v1::agent_loop::{
    CheckpointError, KernelContext, KernelRunError, KernelUsage, TurnCheckpoint, TurnMachine,
};
use codeagent_plugin_agent_runtime::v1::application::TurnSnapshot;
use codeagent_plugin_session_management::storage::StorageError;
use core_contracts::ApprovalId;
use std::{fmt, sync::Arc};
use tokio::task::JoinError;

#[derive(Debug)]
pub enum TurnRunOutcome {
    Completed {
        turn: TurnSnapshot,
        text: String,
        usage: KernelUsage,
    },
    WaitingApproval(PendingApproval),
}

/// 应用层持有的等待审批句柄，只能消费一次。
pub struct PendingApproval(pub(super) Box<WaitingTurn>);

pub(super) struct WaitingTurn {
    pub(super) state: ServerState,
    pub(super) runner: Arc<()>,
    pub(super) machine: TurnMachine,
    pub(super) context: KernelContext,
    pub(super) checkpoint: TurnCheckpoint,
    pub(super) approval_id: ApprovalId,
}

impl PendingApproval {
    pub fn approval_id(&self) -> &ApprovalId {
        &self.0.approval_id
    }

    pub fn usage(&self) -> KernelUsage {
        self.0.checkpoint.usage()
    }

    pub(crate) fn is_durable(&self) -> bool {
        self.0.checkpoint.approval_binding().is_some()
    }
}

impl fmt::Debug for PendingApproval {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("PendingApproval")
            .field("turn_id", &self.0.machine.turn_id)
            .field("approval_id", &self.0.approval_id)
            .finish_non_exhaustive()
    }
}

#[derive(Debug)]
pub enum TurnRunnerError {
    NoStorage,
    MissingInput,
    NotActive,
    CheckpointKeyRequired,
    Checkpoint(CheckpointError),
    CheckpointStorage(authorization_and_approval_contracts::RuntimeApprovalStoreError),
    AlreadyClaimed,
    Shutdown,
    KernelUnavailable,
    /// Runtime 已隔离此执行代次，应用保留原 Turn 供恢复。
    Runtime(agent_runtime_contracts::execution_and_scheduling::AgentError),
    ContextMismatch,
    PinnedRouteUnavailable,
    StateUnavailable,
    Background(JoinError),
    ContextBackend(Box<dyn std::error::Error + Send + Sync>),
    Storage(StorageError),
    Persistence(TurnPersistenceError),
    Kernel(KernelRunError),
}

impl fmt::Display for TurnRunnerError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let detail = match self {
            Self::NoStorage => "turn execution requires persistent storage",
            Self::MissingInput => "persistent turn input is missing",
            Self::NotActive => "turn is not active",
            Self::CheckpointKeyRequired => "persistent approval requires a checkpoint key",
            Self::Checkpoint(error) => return error.fmt(formatter),
            Self::CheckpointStorage(error) => return error.fmt(formatter),
            Self::AlreadyClaimed => "turn already has an execution owner",
            Self::Shutdown => "turn scheduler is stopping",
            Self::KernelUnavailable => "the managed kernel is temporarily unavailable",
            Self::Runtime(error) => return error.fmt(formatter),
            Self::ContextMismatch => "execution context does not match the stored turn",
            Self::PinnedRouteUnavailable => {
                "the originally pinned runtime is temporarily unavailable"
            }
            Self::StateUnavailable => "application state cannot be read",
            Self::Background(_) => "blocking turn operation could not finish",
            Self::ContextBackend(_) | Self::Storage(_) => "persistent turn input could not be read",
            Self::Persistence(_) => "turn result could not be committed",
            Self::Kernel(error) => return error.fmt(formatter),
        };
        formatter.write_str(detail)
    }
}

impl std::error::Error for TurnRunnerError {}
