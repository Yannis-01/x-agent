//! Core-local context/session contracts and pending dependency types.

pub mod context;
pub mod session;
pub mod session_management;
pub mod transcript;
pub mod validation;

pub use session::session_slug;
pub use validation::{parse_permission_mode, permission_mode_name, validate_session_id};

pub use context_management_external_contracts::BoxFuture;
pub use context_management_external_contracts::DecisionAction;
pub use context_management_external_contracts::context::QuerySource;
pub use context_management_external_contracts::session::service::SessionStartEvent;
pub use context_management_external_contracts::session::{SessionStartPayload, SessionStartSource};
pub use context_management_external_contracts::*;
pub use core_contracts::{
    CancellationToken, CheckpointId, SessionId, ToolCallId, TurnId, WorkspaceId,
};
pub use model_access_contracts::inference::ToolSchema;
pub use tool_execution_contracts::{ToolCatalogApi, ToolCatalogError, ToolCatalogService};

pub use session_management::BoxFuture as SessionManagementBoxFuture;
