//! 使用原子发布的验签收据补齐主库安装审计。

use super::InstalledPluginInventory;
use codeagent_plugin_extension_management::InstallReceipt;
use codeagent_plugin_session_management::storage::{PluginInstallationAudit, SqliteStore};
use sha2::{Digest, Sha256};
use std::io;

impl InstalledPluginInventory {
    pub(crate) fn project_installations(&self, store: &SqliteStore) -> io::Result<()> {
        let receipts = self
            .store
            .list_signed_install_receipts(&self.trust)
            .map_err(io::Error::other)?;
        for receipt in receipts {
            project_installation(store, &receipt)?;
        }
        Ok(())
    }
}

pub(super) fn project_installation(
    store: &SqliteStore,
    receipt: &InstallReceipt,
) -> io::Result<()> {
    // 只报已验签工件的身份和摘要，不保存包路径、权限、清单或正文。
    let mut digest = Sha256::new();
    digest.update(b"codeagent.plugin.install.receipt.v1\0");
    digest.update(serde_json::to_vec(receipt).map_err(io::Error::other)?);
    store
        .project_plugin_installation(PluginInstallationAudit {
            plugin_id: &receipt.plugin_id,
            version: &receipt.version,
            package_sha256: &receipt.package_sha256,
            receipt_sha256: &format!("{:x}", digest.finalize()),
        })
        .map_err(io::Error::other)?;
    Ok(())
}
