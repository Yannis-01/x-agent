//! 业务端口的 Cordis 代次适配；具体数据后端由宿主装配。
pub use crate::plugin::approval as plugin;
pub use plugin::*;

/// Identifies checkpoint availability failures reported by the dispatch adapter.
pub fn is_dispatch_checkpoint_failure(
    error: &authorization_and_approval_contracts::RuntimeApprovalStoreError,
) -> bool {
    use authorization_and_approval_contracts::RuntimeApprovalStoreError::*;
    matches!(error, Unavailable | WriteContention | OutcomeUnknown)
}
