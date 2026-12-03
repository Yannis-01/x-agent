//! Replaceable backend factory with fresh in-memory defaults.
pub mod memory;
use super::ApprovalLimits;
pub use memory::MemoryApprovalStore;
use permission_approval_contracts::permission_approval::*;
use std::sync::Arc;

/// Fresh business store factory with configured clock and limits.
pub struct MemoryStoreFactory {
    limits: ApprovalLimits,
    clock: Arc<dyn ApprovalClock>,
}
impl MemoryStoreFactory {
    /// No plugin instance identity is passed into storage.
    pub fn new(limits: ApprovalLimits, clock: Arc<dyn ApprovalClock>) -> Self {
        Self { limits, clock }
    }
}
impl ApprovalStoreFactory for MemoryStoreFactory {
    fn open(&self) -> ApprovalFuture<'_, Arc<dyn ApprovalStore>> {
        Box::pin(async move {
            Ok(Arc::new(MemoryApprovalStore::new(
                self.limits.clone(),
                self.clock.clone(),
            )?) as Arc<dyn ApprovalStore>)
        })
    }
}
