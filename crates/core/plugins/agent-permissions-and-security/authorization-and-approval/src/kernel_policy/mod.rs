//! AgentKernel v1 PolicyService port adapter for the authorization_and_approval
//! unit. Reuses the CapabilityGateway rule engine and a kernel approval ledger,
//! and synchronises every decision into the RunStore grant mirror before it is
//! reported effective. The Cordis service adapter lives in crate::plugin::kernel_policy.

mod adapter;
mod deadline;
mod ledger;
pub use deadline::ApprovalDeadlinePolicy;

pub use adapter::{
    KernelPolicyAdapter, KernelPolicyAssembly, ToolCapability, ToolPermissionVerdict,
    ToolVerdictLookup,
};
pub use ledger::{
    ApprovalLedger, ApprovalRecord, ApprovalState, MemoryApprovalLedger, SqliteApprovalLedger,
};

pub use crate::plugin::kernel_policy as plugin;
pub use plugin::KernelPolicyPlugin;
