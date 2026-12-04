//! 确定性执行内核。负责预算统计、取消状态和合法 Turn 状态迁移，
//! 持久化及外部副作用由应用层负责。

mod execution;
mod execution_limits;
mod execution_ports;
mod turn_machine;
#[cfg(feature = "cordis")]
pub use crate::v1::plugin::agent_loop as plugin;

#[cfg(feature = "cordis")]
pub use plugin::{KernelPlugin, KernelPrerequisite, KernelService, KernelUnavailable};
#[cfg(feature = "cordis")]
pub use plugin::{TextKernelPlugin, TextKernelService};

pub use execution::{
    CheckpointError, CheckpointSealKey, Kernel, KernelContext, KernelOutcome, KernelRunError,
    KernelTurnInput, TextBudgetSnapshot, TextRetryBudget, TurnCheckpoint, WaitingCheckpointBinding,
};
pub use execution_limits::{KernelLimits, KernelUsage, ModelUsage};
pub use execution_ports::{
    ApprovalCapability, ApprovalRisk, EmptyToolGateway, KernelMessage, KernelModelProvider,
    KernelModelRequest, KernelTextGateway, ModelAction, ModelCallObserver, ModelFailure,
    ModelReply, ObservationFuture, TextOperation, TextProviderIdentity, TextToolCall,
    TextToolFeedback, TextToolOutcome, TurnModelRuntime,
};

pub use core_contracts::{Budget, KernelError};

pub use turn_machine::TurnMachine;

#[cfg(test)]
#[path = "../../../tests/unit/v1/agent_loop/tests.rs"]
mod tests;
