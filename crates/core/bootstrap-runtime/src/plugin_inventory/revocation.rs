//! 只在健康主库上投影签名包撤销，维护备份保持只读。

use super::InstalledPluginInventory;
use codeagent_plugin_extension_management::{
    ActivationError, PluginPackagePin, PluginRevocationMode, ReplacePolicy, RevokedPluginVersion,
    RuntimeKind, StateMigration, VerifiedStateSchema,
};
use codeagent_plugin_session_management::storage::{PluginRevocation, SqliteStore};
use std::io;

impl InstalledPluginInventory {
    pub(crate) fn verified_revoked_manifest(
        &self,
        plugin_id: &str,
        pin: &PluginPackagePin,
    ) -> Result<
        Option<codeagent_plugin_extension_management::PluginManifest>,
        codeagent_plugin_extension_management::InstallationError,
    > {
        self.store
            .verified_revoked_manifest(plugin_id, pin, &self.trust)
    }

    pub(crate) fn historical_state_migration(
        &self,
        plugin_id: &str,
        pin: &PluginPackagePin,
    ) -> Result<StateMigration, ActivationError> {
        self.store
            .historical_state_migration(plugin_id, pin, &self.trust)
    }

    pub(crate) fn historical_state_schema(
        &self,
        plugin_id: &str,
        pin: &PluginPackagePin,
    ) -> Result<VerifiedStateSchema, ActivationError> {
        self.store
            .historical_state_schema(plugin_id, pin, &self.trust)
    }

    pub(crate) fn project_revocation(
        &self,
        store: &SqliteStore,
        record: &RevokedPluginVersion,
    ) -> io::Result<()> {
        let receipt = &record.receipt;
        // 已撤销版本不再进入有效清单。永久撤销证明仍绑定最初验签安装。
        super::installation_audit::project_installation(store, receipt)?;
        let runtime_kind = match receipt.runtime_kind {
            RuntimeKind::Worker => "worker",
            RuntimeKind::Wasm => "wasm",
            RuntimeKind::Builtin => {
                return Err(io::Error::other(
                    "built-in plugins do not have signed packages",
                ));
            }
        };
        let replace_policy = match record.replace_policy {
            ReplacePolicy::Fixed => "fixed",
            ReplacePolicy::Allowlisted => "allowlisted",
            ReplacePolicy::Disabled => "disabled",
        };
        store
            .project_plugin_revocation(PluginRevocation {
                plugin_id: &receipt.plugin_id,
                version: &receipt.version,
                host_api_range: &record.host_api_range,
                runtime_kind,
                replace_policy,
                manifest_sha256: &receipt.manifest_sha256,
                signature_sha256: &receipt.signature_sha256,
                package_sha256: &receipt.package_sha256,
                state_schema_sha256: record.state_schema_sha256.as_deref(),
                storage_reference: &record.storage_reference,
                reason: &record.reason,
                revoked_at_unix_seconds: record.revoked_at_unix_seconds,
                emergency: record.mode == PluginRevocationMode::Emergency,
            })
            .map_err(io::Error::other)?;
        Ok(())
    }

    pub(crate) fn project_revocations(&self, store: &SqliteStore) -> io::Result<()> {
        for record in self.store.list_revocations().map_err(io::Error::other)? {
            self.project_revocation(store, &record)?;
        }
        // 插件目录单独回退时，当前主库中的已知撤销记录也应禁止恢复授权。
        for (id, version) in store
            .projected_plugin_revocations()
            .map_err(io::Error::other)?
        {
            if !self
                .store
                .is_revoked(&id, &version)
                .map_err(io::Error::other)?
            {
                return Err(io::Error::other(
                    "plugin revocation evidence is missing from the installation store",
                ));
            }
        }
        Ok(())
    }
}
