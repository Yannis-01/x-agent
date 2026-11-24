//! 在探测全部初始选版成功前，路由和装配位置仍由启动过程持有。

use super::{InstalledPluginInventory, PluginPackagePin, WasiOnline};
use crate::wasi_tool::invocation::WasiProbeOutcome;
use std::io;

pub(super) struct StartupReservation {
    inventory: InstalledPluginInventory,
    releases: Vec<(String, PluginPackagePin)>,
}

impl StartupReservation {
    pub(super) fn reserve(
        inventory: InstalledPluginInventory,
        releases: Vec<(String, PluginPackagePin)>,
    ) -> io::Result<Self> {
        inventory.register_runtime_startup(&releases)?;
        Ok(Self {
            inventory,
            releases,
        })
    }

    pub(super) fn keep(mut self) {
        self.releases.clear();
    }
}

impl Drop for StartupReservation {
    fn drop(&mut self) {
        // 探测报错或启动被取消时，释放整批位置，允许可信启动器重试。
        for (id, _) in &self.releases {
            self.inventory.finish_runtime_selection(id, None);
        }
    }
}

impl WasiOnline {
    pub(super) async fn probe_startup(&self) -> io::Result<()> {
        let releases = self
            .routes
            .lock()
            .map_err(|_| io::Error::other("WASI startup routes are unavailable"))?
            .iter()
            .filter_map(|(id, release)| Some((id.clone(), release.active.as_ref()?.clone())))
            .collect::<Vec<_>>();
        // 只探测将要发布的确切选版。停用记录没有可供调度或探测的实例。
        for (id, release) in &releases {
            if release.probe().await != WasiProbeOutcome::Healthy {
                return Err(io::Error::other(format!(
                    "configured WASI package {id} failed its startup health probe"
                )));
            }
        }
        // 只有整批探测通过，才记录每个确切选版的装配诊断。
        for (_, release) in releases {
            release.record_optional_dependency_diagnostic();
        }
        Ok(())
    }
}
