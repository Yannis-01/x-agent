//! AgentKernel ToolPort adapter of the Tool Runtime (PR-3).
//!
//! Splits the existing ToolGateway into side-effect-free preparation and
//! permit-gated execution, persists trustworthy receipts with durable one-time
//! permit acceptance, and fails closed for tools whose Before/Ask/Guards hooks
//! are not audited side-effect-free. The Cordis service adapter publishing
//! `agent_kernel.tool_port.v1` lives in `crate::plugin::kernel_tool_port`.

pub mod digest;
mod hook_audit;
mod owner;
mod port;
mod receipt_store;
pub mod verdict;

pub use hook_audit::{HookDisposition, ToolHookAudit, ToolHookClassification};
pub use owner::ExecutionOwnerRegistry;
pub use port::{FrozenCatalog, KernelToolPort, ToolContextFactory};
pub use verdict::{PermissionVerdict, VerdictRegistry, shared as shared_verdicts};
pub use receipt_store::{
    Acceptance, ReceiptRow, ReceiptState, SettledReceipt, SqliteReceiptStore,
};
