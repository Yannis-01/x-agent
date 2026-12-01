//! 已装配签名包在每次派发前检查永久撤销账本。

use super::InstalledPluginInventory;
use codeagent_plugin_extension_management::{
    InstallationError, PluginInstallationStore, PluginPackagePin,
};
use core_contracts::ErrorCategory;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

#[derive(Clone)]
pub(crate) struct PluginDispatchFence {
    store: Arc<PluginInstallationStore>,
    plugin_id: String,
    pin: PluginPackagePin,
    revoked: Arc<AtomicBool>,
}

impl InstalledPluginInventory {
    pub(crate) fn dispatch_fence(
        &self,
        plugin_id: &str,
        pin: PluginPackagePin,
    ) -> PluginDispatchFence {
        PluginDispatchFence {
            store: Arc::clone(&self.store),
            plugin_id: plugin_id.to_owned(),
            pin,
            revoked: Arc::default(),
        }
    }
}

impl PluginDispatchFence {
    pub(crate) fn publication_permit(&self) -> Result<std::fs::File, ErrorCategory> {
        self.publication_permit_with(PluginInstallationStore::dispatch_publication_permit)
    }

    pub(crate) fn try_publication_permit(&self) -> Result<std::fs::File, ErrorCategory> {
        self.publication_permit_with(PluginInstallationStore::try_dispatch_publication_permit)
    }

    pub(crate) fn try_read_dispatch_permit(&self) -> Result<std::fs::File, ErrorCategory> {
        self.publication_permit_with(PluginInstallationStore::try_dispatch_read_permit)
    }

    fn publication_permit_with(
        &self,
        acquire: impl FnOnce(
            &PluginInstallationStore,
            &str,
            &PluginPackagePin,
        ) -> Result<std::fs::File, InstallationError>,
    ) -> Result<std::fs::File, ErrorCategory> {
        if self.revoked.load(Ordering::Acquire) {
            return Err(ErrorCategory::PermissionDenied);
        }
        match acquire(&self.store, &self.plugin_id, &self.pin) {
            Ok(permit) => Ok(permit),
            Err(InstallationError::Revoked) => {
                self.revoked.store(true, Ordering::Release);
                Err(ErrorCategory::PermissionDenied)
            }
            Err(InstallationError::Io(error)) if error.kind() == std::io::ErrorKind::WouldBlock => {
                Err(ErrorCategory::Conflict)
            }
            Err(_) => Err(ErrorCategory::Unavailable),
        }
    }

    pub(crate) fn check(&self) -> Result<(), ErrorCategory> {
        // 旧 Turn 保留签名选版，但永久撤销优先。缺失记录与读取失败分别处理。
        if self.revoked.load(Ordering::Acquire) {
            return Err(ErrorCategory::PermissionDenied);
        }
        match self.store.is_dispatch_revoked(&self.plugin_id, &self.pin) {
            Ok(false) if !self.revoked.load(Ordering::Acquire) => Ok(()),
            Ok(_) => {
                // 已观察到的撤销在本实例内保持生效，即使稍后账本文件被移走。
                self.revoked.store(true, Ordering::Release);
                Err(ErrorCategory::PermissionDenied)
            }
            Err(_) => Err(ErrorCategory::Unavailable),
        }
    }
}
