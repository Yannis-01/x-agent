//! 权限插件：会话权限模式、权限规则、六种权限模式和权限判断。
//! 协议部分在 `contracts` 模块，和实现放在同一个 crate 里。
pub mod contracts;
pub mod event_envelope;
pub mod permission_evaluate;
pub mod permission_modes;
pub mod permission_rules;
pub mod permission_updates;
pub mod plugin;

mod descriptor;
pub use descriptor::{DESCRIPTOR, PLUGIN_ID};
pub use permission_evaluate::plan_mode_tools::{
    ENTER_PLAN_MODE, EXIT_PLAN_MODE, PlanModeTools, is_plan_mode_tool,
};
pub use permission_evaluate::{EvaluatePermission, PermissionConfig, SessionPermissionMode};
pub use plugin::permission_evaluate::PermissionEvaluatePlugin;
pub use plugin::{Activation, Factory};

mod env_access;
