//! One L2 crate with separately owned implementation components.
extern crate self as codeagent_plugin_authorization_and_approval;
pub mod approval;
pub mod gateway;
pub mod plugin;

mod descriptor;
pub use descriptor::{DESCRIPTOR, PLUGIN_ID};
pub use plugin::{Activation, Factory};
pub mod permission_approval;
pub mod permission_approval_effects;
pub mod permission_evaluate;
pub mod permission_modes;
pub mod permission_rules;
pub use permission_approval::{
    ApprovalConfig, ApprovalLimits, HandleToolExecuteAsk, PermissionApproval, ToolExecuteAskRequest,
    ToolExecuteAskResolution, ToolExecuteAskRoute,
};
pub use permission_evaluate::{EvaluatePermission, PermissionConfig, SessionPermissionMode};
pub use plugin::permission_approval::PermissionApprovalPlugin;
pub use plugin::permission_evaluate::PermissionEvaluatePlugin;
