//! Replaceable backend factory with fresh in-memory defaults.
mod handoff;
pub mod memory;
use super::ApprovalLimits;
use crate::contracts::permission_approval::*;
pub use memory::MemoryApprovalStore;
use std::sync::Arc;

/// Fresh business store factory with configured clock and limits.
pub struct MemoryStoreFactory {
    limits: ApprovalLimits,
    clock: Arc<dyn ApprovalClock>,
    settings_timeout: super::config::SettingsTimeout,
}
impl MemoryStoreFactory {
    /// No plugin instance identity is passed into storage.
    pub fn new(limits: ApprovalLimits, clock: Arc<dyn ApprovalClock>) -> Self {
        Self {
            limits,
            clock,
            settings_timeout: super::config::settings_timeout(),
        }
    }
    /// 让存储使用配置里的默认超时；与审批协调器共用同一个值。
    pub fn with_settings_timeout(mut self, cell: super::config::SettingsTimeout) -> Self {
        self.settings_timeout = cell;
        self
    }
}
impl ApprovalStoreFactory for MemoryStoreFactory {
    fn open(&self) -> ApprovalFuture<'_, Arc<dyn ApprovalStore>> {
        Box::pin(async move {
            let store = MemoryApprovalStore::new(self.limits.clone(), self.clock.clone())?
                .with_settings_timeout(self.settings_timeout.clone());
            Ok(Arc::new(store) as Arc<dyn ApprovalStore>)
        })
    }
}
