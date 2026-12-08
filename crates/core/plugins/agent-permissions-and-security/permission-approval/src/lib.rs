//! 审批插件：创建询问、回复审批、始终允许和审批风险解释。
//! 协议部分在 `contracts` 模块，和实现放在同一个 crate 里。
pub mod contracts;
pub mod permission_approval;
pub mod permission_approval_effects;
pub mod plugin;

mod descriptor;
pub use descriptor::{DESCRIPTOR, PLUGIN_ID};
pub use permission_approval::{
    ApprovalConfig, ApprovalLimits, HandleToolExecuteAsk, PermissionApproval,
    ToolExecuteAskRequest, ToolExecuteAskResolution, ToolExecuteAskRoute,
};
pub use plugin::permission_approval::PermissionApprovalPlugin;
pub use plugin::permission_explanation::PermissionExplanationPlugin;
pub use plugin::{Activation, Factory};
