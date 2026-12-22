//! 权限插件：会话权限模式、权限规则、六种权限模式和权限判断。
//! 协议部分在 `contracts` 模块，和实现放在同一个 crate 里。
pub mod contracts;
pub mod event_envelope;
pub mod permission_evaluate;
pub mod permission_modes;
pub mod permission_rules;
pub mod permission_updates;
pub mod plugin;
mod prompt_section;

/// 权限插件诊断日志的统一 target；由宿主的本机诊断白名单接收。
///
/// 日志只写固定事件名和分类字段。规则原文、路径、工具参数和错误原文都不进入日志。
pub const LOG_TARGET: &str = "codeagent_permission";

mod descriptor;
pub use descriptor::{DESCRIPTOR, PLUGIN_ID};
pub use permission_evaluate::plan_mode_tools::{
    ENTER_PLAN_MODE, EXIT_PLAN_MODE, PlanModeTools, is_plan_mode_tool,
};
pub use permission_evaluate::{EvaluatePermission, PermissionConfig, SessionPermissionMode};
pub use plugin::permission_evaluate::PermissionEvaluatePlugin;
pub use plugin::{Activation, Factory};

mod env_access;

// 外部标识仅在诊断边界过滤，不改动协议值和关联键。
fn diagnostic_id(id: &str) -> Option<&str> {
    let valid = |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.');
    ((1..=128).contains(&id.len()) && id.bytes().all(valid)).then_some(id)
}
