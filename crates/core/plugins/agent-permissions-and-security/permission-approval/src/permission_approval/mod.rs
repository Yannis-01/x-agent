//! Independent approval business state and effect coordination.
#![warn(missing_docs)]
pub mod check_permission_approval_plan;
pub mod config;
pub(super) mod create_permission_ask;
pub mod danger_marking;
pub mod deadline;
pub mod effects;
pub mod explain_permission;
pub mod handle_tool_execute_ask;
pub mod process_permission_approval;
pub mod publish_permission_events;
pub mod state;
pub mod store;
pub use config::{ApprovalConfig, ApprovalLimits};
pub use handle_tool_execute_ask::{
    HandleToolExecuteAsk, ToolExecuteAskRequest, ToolExecuteAskResolution, ToolExecuteAskRoute,
};
pub use process_permission_approval::PermissionApproval;
pub use publish_permission_events::PermissionEvent;
pub use store::{MemoryApprovalStore, MemoryStoreFactory};
