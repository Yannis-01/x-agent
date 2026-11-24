//! 本机服务在实例锁内复用离线插件签名撤销账本。

use super::InstalledPluginInventory;
use agent_plugin_manager::{InstallationError, PluginPackagePin, RevokedPluginVersion};

impl InstalledPluginInventory {
    pub(crate) fn publish_emergency_revocation(
        &self,
        plugin_id: &str,
        pin: &PluginPackagePin,
        reason: &str,
        stop: impl Fn() -> bool,
    ) -> Result<(RevokedPluginVersion, bool), InstallationError> {
        self.store
            .revoke_installed_emergency_until(plugin_id, pin, reason, &self.trust, stop)
    }

    pub(crate) fn has_exact_revocation(&self, plugin_id: &str, pin: &PluginPackagePin) -> bool {
        matches!(self.store.is_dispatch_revoked(plugin_id, pin), Ok(true))
    }
}
