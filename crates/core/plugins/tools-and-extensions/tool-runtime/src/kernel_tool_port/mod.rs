//! AgentKernel ToolPort adapter of the Tool Runtime (PR-3).
//!
//! Splits the existing ToolGateway into side-effect-free preparation and
//! permit-gated execution, persists trustworthy receipts with durable one-time
//! permit acceptance, and fails closed for tools whose Before/Ask/Guards hooks
//! are not audited side-effect-free. The Cordis service adapter publishing
//! `agent_kernel.tool_port.v1` lives in `crate::plugin::kernel_tool_port`.

pub mod digest;
mod hook_audit;

use std::sync::Arc;
mod owner;
mod port;
mod receipt_store;
pub mod verdict;

pub use hook_audit::{HookDisposition, ToolHookAudit, ToolHookClassification};
pub use owner::ExecutionOwnerRegistry;
pub use port::{FrozenCatalog, KernelToolPort, ToolContextFactory};
pub use verdict::{PermissionVerdict, VerdictRegistry, shared as shared_verdicts};

/// 进程内共享的工具适配层登记表句柄：由适配层每次挂载时更新，供装配代码取用。
///
/// 用可替换的存放方式而不是一次性单元：服务重新装配会得到新的登记表，
/// 权限服务必须查询当前这一代，否则会把结论查到已退役的登记表上。
static SHARED_OWNERS: std::sync::Mutex<Option<Arc<ExecutionOwnerRegistry>>> = std::sync::Mutex::new(None);

/// 登记或替换当前这一代工具适配层的登记表句柄。
pub fn set_shared_owners(owners: Arc<ExecutionOwnerRegistry>) {
    if let Ok(mut slot) = SHARED_OWNERS.lock() {
        *slot = Some(owners);
    }
}

/// 取当前这一代工具适配层的登记表句柄；适配层尚未挂载时为 `None`。
pub fn try_shared_owners() -> Option<Arc<ExecutionOwnerRegistry>> {
    SHARED_OWNERS.lock().ok().and_then(|slot| slot.clone())
}
pub use receipt_store::{
    Acceptance, ReceiptRow, ReceiptState, SettledReceipt, SqliteReceiptStore,
};
