//! 审批插件：创建询问、回复审批、始终允许和审批风险解释。
//! 协议部分在 `contracts` 模块，和实现放在同一个 crate 里。
pub mod contracts;
mod http;
pub mod permission_approval;
pub mod permission_approval_effects;
pub mod plugin;

mod descriptor;
/// 审批插件诊断日志的统一 target；由宿主的本机诊断白名单接收。
///
/// 日志只写固定事件名和标识字段。审批的展示内容、工具参数和错误原文都不进入日志。
pub const LOG_TARGET: &str = "codeagent_approval";

pub use descriptor::{DESCRIPTOR, PLUGIN_ID};
pub use http::HTTP_ROUTES;
pub use permission_approval::{
    ApprovalConfig, ApprovalLimits, HandleToolExecuteAsk, PermissionApproval,
    ToolExecuteAskRequest, ToolExecuteAskResolution, ToolExecuteAskRoute,
};
pub use plugin::permission_approval::PermissionApprovalPlugin;
pub use plugin::permission_explanation::PermissionExplanationPlugin;
pub use plugin::{Activation, Factory};

// 外部标识仅在诊断边界过滤，不改动协议值和关联键。
fn diagnostic_id(id: &str) -> Option<&str> {
    let valid = |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.');
    ((1..=128).contains(&id.len()) && id.bytes().all(valid)).then_some(id)
}
