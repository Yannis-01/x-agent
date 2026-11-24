//! 由持有实例锁的可信启动器选择已安装的 WASI 工件。

use super::LocalService;
use crate::{WasiTextBinding, WasiTextCatalog};
use std::io;

impl LocalService {
    /// 加载由调用方持有的静态目录。服务启动时统一装配应使用 configure_wasi。
    pub fn load_wasi_text_tools(
        &self,
        bindings: &[WasiTextBinding],
    ) -> io::Result<WasiTextCatalog> {
        if self.maintenance || bindings.is_empty() {
            return Ok(WasiTextCatalog::default());
        }
        for binding in bindings {
            self.reject_worker_for_wasi_role(binding.plugin_id(), Some(binding.operation()))?;
        }
        let policy = self.wasi_policy()?;
        let inventory = self
            .plugin_inventory
            .as_ref()
            .ok_or_else(|| io::Error::other("WASI tool requires an installation store"))?;
        let host = self.wasi_host_service()?;
        let manager = self.plugin_manager_service()?;
        WasiTextCatalog::load(bindings, &policy, &host, |binding| {
            let package = inventory
                .load_verified(binding.plugin_id(), binding.version())
                .map_err(|_| io::Error::other("configured WASI package could not be verified"))?;
            manager
                .accept_verified(&package)
                .map_err(io::Error::other)?;
            let fence = inventory.wasi_dispatch_fence(
                binding.plugin_id(),
                (&package).into(),
                manager.clone(),
            );
            Ok((package, fence))
        })
    }
}
