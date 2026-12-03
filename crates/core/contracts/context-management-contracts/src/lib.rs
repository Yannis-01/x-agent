//! Core-local context/session contracts and pending dependency types.

pub mod context;
pub mod session;
pub mod session_management;
pub mod transcript;

pub use context_management_external_contracts::BoxFuture;
pub use context_management_external_contracts::DecisionAction;
pub use context_management_external_contracts::pending_deps;
pub use context_management_external_contracts::*;
pub use core_contracts::{CancellationToken, CheckpointId, SessionId, TurnId, WorkspaceId};

pub use session_management::BoxFuture as SessionManagementBoxFuture;
