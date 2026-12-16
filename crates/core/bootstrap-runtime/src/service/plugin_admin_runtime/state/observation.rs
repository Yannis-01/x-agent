//! 选版与观测在同一协调锁内采集，避免把排空实例的数据标为当前版本。

use super::*;
use crate::service::worker_health::{WorkerHealthView, WorkerProbeTarget};
use codeagent_plugin_extension_management::PluginLoad;

impl RunningSelection {
    pub(in crate::service::plugin_admin_runtime) fn observe_health(
        &self,
        selection: &PluginAdminStatus,
    ) -> WorkerHealthView {
        WorkerHealthView::managed(
            selection.active_version.is_some(),
            self.matching_instance(selection)
                .map(|(instance, load)| (&instance.worker, load)),
            self.matching_fault(selection),
        )
    }

    pub(in crate::service::plugin_admin_runtime) fn worker_probe_target(
        &self,
        selection: &PluginAdminStatus,
    ) -> WorkerProbeTarget {
        let worker = self.matching_instance(selection).map(|(instance, load)| {
            let fence = self
                .launcher
                .probe_fence(self.binding.plugin_id(), instance.pin.clone());
            (&instance.worker, load, fence)
        });
        WorkerProbeTarget::capture(
            selection.active_version.clone(),
            worker,
            self.matching_fault(selection),
        )
    }

    fn matching_fault(
        &self,
        selection: &PluginAdminStatus,
    ) -> Option<core_runtime_services::worker_host::WorkerFault> {
        let (pin, fault) = self.unavailable_fault.as_ref()?;
        (selection.active_version.as_deref() == Some(pin.version.as_str())
            && selection.active_package_sha256.as_deref() == Some(pin.package_sha256.as_str()))
        .then_some(*fault)
    }

    fn matching_instance(
        &self,
        selection: &PluginAdminStatus,
    ) -> Option<(&Instance, Option<&PluginLoad>)> {
        let pin = selection
            .active_version
            .as_deref()
            .zip(selection.active_package_sha256.as_deref());
        self.active
            .as_ref()
            .filter(|instance| {
                pin == Some((
                    instance.pin.version.as_str(),
                    instance.pin.package_sha256.as_str(),
                ))
            })
            .map(|instance| {
                let load = self
                    .router
                    .load_entry(self.binding.plugin_id(), &instance.pin.version)
                    .ok();
                (instance, load)
            })
    }
}
