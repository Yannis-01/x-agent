//! AgentKernel v1 PolicyService port adapter for the authorization_and_approval
//! unit. Reuses the CapabilityGateway rule engine and a kernel approval ledger,
//! and synchronises every decision into the RunStore grant mirror before it is
//! reported effective. The Cordis service adapter lives in crate::plugin::kernel_policy.

mod adapter;
mod ledger;

use std::sync::Arc;

pub use adapter::{
    KernelPolicyAdapter, KernelPolicyAssembly, ToolCapability, ToolPermissionVerdict, ToolVerdictLookup,
};
pub use ledger::{
    ApprovalLedger, ApprovalRecord, ApprovalState, MemoryApprovalLedger, SqliteApprovalLedger,
};

pub use crate::plugin::kernel_policy as plugin;
pub use plugin::KernelPolicyPlugin;

/// 进程内共享的「调用编号 → 请求执行的工具名称」查询句柄。
///
/// 由权限服务每次挂载时更新（服务重新装配后是新的句柄）；内核事件出口发布审批
/// 请求时取当前这一代，避免查到已退役的权限服务上。
static APPROVAL_TOOL_NAMES: std::sync::Mutex<
    Option<Arc<dyn Fn(&core_contracts::agent_kernel::CallId) -> Option<String> + Send + Sync>>,
> = std::sync::Mutex::new(None);

/// 登记或替换当前这一代权限服务的「调用编号 → 工具名称」查询句柄。
pub fn set_approval_tool_names(
    lookup: Arc<dyn Fn(&core_contracts::agent_kernel::CallId) -> Option<String> + Send + Sync>,
) {
    if let Ok(mut slot) = APPROVAL_TOOL_NAMES.lock() {
        *slot = Some(lookup);
    }
}

/// 取当前这一代权限服务的「调用编号 → 工具名称」查询句柄；权限服务尚未挂载时为 `None`。
pub fn try_approval_tool_names(
) -> Option<Arc<dyn Fn(&core_contracts::agent_kernel::CallId) -> Option<String> + Send + Sync>> {
    APPROVAL_TOOL_NAMES.lock().ok().and_then(|slot| slot.clone())
}
