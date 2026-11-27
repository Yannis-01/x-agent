//! 精确签名包共享在途调用登记，覆盖固定、在线和旧租约中的组件。

use super::{InstalledPluginInventory, PluginDispatchFence};
use codeagent_plugin_extension_management::{
    ActivationError, PluginActivation, PluginManagerService, PluginManifest, PluginPackagePin,
};
use core_contracts::{CancellationToken, ErrorCategory};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};
use tokio::sync::watch;

type PackageIdentity = (String, String, String);

#[derive(Default)]
pub(super) struct WasiInvocations(Mutex<HashMap<PackageIdentity, Arc<PackageInvocations>>>);

impl WasiInvocations {
    fn package(&self, plugin_id: &str, pin: &PluginPackagePin) -> Arc<PackageInvocations> {
        self.0
            .lock()
            .expect("WASI invocation registry lock poisoned")
            .entry(package_identity(plugin_id, pin))
            .or_default()
            .clone()
    }

    fn existing(&self, plugin_id: &str, pin: &PluginPackagePin) -> Option<Arc<PackageInvocations>> {
        self.0
            .lock()
            .expect("WASI invocation registry lock poisoned")
            .get(&package_identity(plugin_id, pin))
            .cloned()
    }
}

fn package_identity(plugin_id: &str, pin: &PluginPackagePin) -> PackageIdentity {
    (
        plugin_id.to_owned(),
        pin.version.clone(),
        pin.package_sha256.clone(),
    )
}

struct PackageInvocations {
    cancellation: CancellationToken,
    active: watch::Sender<usize>,
}

impl Default for PackageInvocations {
    fn default() -> Self {
        Self {
            cancellation: CancellationToken::new(),
            active: watch::channel(0).0,
        }
    }
}

impl PackageInvocations {
    fn enter(self: &Arc<Self>) -> Result<WasiInvocation, ErrorCategory> {
        if !self.active.send_if_modified(|count| {
            if self.cancellation.is_cancelled() {
                return false;
            }
            *count += 1;
            true
        }) {
            return Err(ErrorCategory::PermissionDenied);
        }
        Ok(WasiInvocation(Arc::clone(self)))
    }

    async fn stop(&self) {
        // 关闭与登记共用同一写锁。读到零后不会再有新调用加入。
        self.active.send_if_modified(|_| {
            self.cancellation.cancel();
            false
        });
        self.active
            .subscribe()
            .wait_for(|count| *count == 0)
            .await
            .expect("WASI invocation registry retains the sender");
    }
}

pub(crate) struct WasiInvocation(Arc<PackageInvocations>);

impl WasiInvocation {
    pub(crate) fn cancellation(&self) -> &CancellationToken {
        &self.0.cancellation
    }
}

impl Drop for WasiInvocation {
    fn drop(&mut self) {
        self.0.active.send_modify(|count| *count -= 1);
    }
}

#[derive(Clone)]
pub(crate) struct WasiDispatchFence {
    dispatch: PluginDispatchFence,
    invocations: Arc<PackageInvocations>,
    manager: Arc<PluginManagerService>,
}

impl WasiDispatchFence {
    pub(crate) fn enter(&self) -> Result<WasiInvocation, ErrorCategory> {
        // 已登记的调用继续使用原实例。等待包锁时退出的代次不能登记新调用。
        self.manager
            .select_route(|| {
                self.dispatch.check()?;
                self.invocations.enter()
            })
            .map_err(|_| ErrorCategory::Unavailable)?
    }

    pub(crate) fn check_result(&self) -> Result<(), ErrorCategory> {
        if self.is_stopped() {
            return Err(ErrorCategory::Cancelled);
        }
        Ok(())
    }

    pub(crate) fn is_stopped(&self) -> bool {
        self.invocations.cancellation.is_cancelled()
    }
}

impl InstalledPluginInventory {
    pub(crate) fn wasi_dispatch_fence(
        &self,
        plugin_id: &str,
        pin: PluginPackagePin,
        manager: Arc<PluginManagerService>,
    ) -> WasiDispatchFence {
        WasiDispatchFence {
            invocations: self.wasi_invocations.package(plugin_id, &pin),
            dispatch: self.dispatch_fence(plugin_id, pin),
            manager,
        }
    }

    pub(crate) async fn stop_wasi_package(&self, plugin_id: &str, pin: &PluginPackagePin) {
        // 尚未装配的包无需清退，已写入的独立账本负责其后续派发检查。
        if let Some(package) = self.wasi_invocations.existing(plugin_id, pin) {
            package.stop().await;
            self.retire_runtime_selection(plugin_id, pin);
        }
    }

    pub(crate) fn emergency_wasi_baseline(
        &self,
        plugin_id: &str,
        version: &str,
    ) -> Result<Option<(PluginPackagePin, PluginManifest)>, ActivationError> {
        self.store
            .emergency_wasi_baseline(plugin_id, version, &self.trust)
    }

    pub(crate) fn initialize_wasi_activation(
        &self,
        plugin_id: &str,
        pin: &PluginPackagePin,
        manager: &PluginManagerService,
    ) -> Result<PluginActivation, ActivationError> {
        self.store
            .initialize_wasi_activation_if(plugin_id, pin, &self.trust, || {
                manager.is_available().then_some(())
            })
    }
}

#[cfg(test)]
#[path = "../../tests/unit/plugin_inventory/wasi_invocations/tests.rs"]
mod tests;
