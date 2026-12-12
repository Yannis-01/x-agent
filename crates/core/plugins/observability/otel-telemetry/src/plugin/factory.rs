//! The logical owner is stable while its Cordis components retain their service names.
use super::OtelTelemetryPlugin;
use crate::{Config, LOG_TARGET};
use cordis_plugin_sdk::{Context, DisposeReport, FiberHandle, Plugin};
use std::io;

/// Factory bound to this logical plugin in the Core catalog.
pub struct Factory;
/// Handle for a mounted telemetry component.
pub struct Activation {
    handle: FiberHandle,
}
impl Factory {
    /// Return this plugin's built-in catalog entry.
    pub fn descriptor(
        &self,
    ) -> &'static core_contracts::plugin_descriptor::LogicalPluginDescriptor {
        crate::DESCRIPTOR
    }

    /// Resolve the optional built-in before Cordis allocates a Fiber.
    /// A disabled or invalid destination must not create an idle collector.
    pub fn registration(&self) -> Option<(OtelTelemetryPlugin, Config)> {
        match Config::from_env() {
            Ok(config) => config.map(|config| (OtelTelemetryPlugin, config)),
            Err(_) => {
                tracing::warn!(target: LOG_TARGET, "OTel telemetry configuration rejected");
                None
            }
        }
    }

    /// Reject accidental cross-L2 assembly. This is a wiring check, not an authorization credential.
    pub async fn activate<P: Plugin>(
        &self,
        context: &Context,
        component: P,
        config: P::Config,
    ) -> io::Result<Activation> {
        let source = std::any::type_name::<P>()
            .split("::")
            .next()
            .unwrap_or_default();
        if crate::DESCRIPTOR.crate_name != Some(source) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "component belongs to another logical plugin",
            ));
        }
        let handle = context
            .plugin(component, config)
            .await
            .map_err(io::Error::other)?;
        Ok(Activation { handle })
    }
}
impl Activation {
    /// Observe the Cordis fiber that owns this generation.
    pub fn fiber(&self) -> &FiberHandle {
        &self.handle
    }
    /// Retire listeners and allow a bounded interval to drain completed spans.
    pub async fn deactivate(self) -> io::Result<DisposeReport> {
        self.handle.dispose().await.map_err(io::Error::other)
    }
}
