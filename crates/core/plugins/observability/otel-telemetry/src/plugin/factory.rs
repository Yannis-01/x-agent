//! The logical owner is stable while its Cordis components retain their service names.
use super::OtelTelemetryPlugin;
use crate::{Config, config::Source, env_access};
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

    /// The host calls this after installing the environment adapter. Its
    /// availability is the lifecycle guard, not the value of the legacy switch.
    pub fn registration(&self) -> Option<(OtelTelemetryPlugin, Config)> {
        env_access::ENVIRONMENT.read(env_access::ENABLED).ok()?;
        Some((
            OtelTelemetryPlugin,
            Config {
                source: Source::Hosted,
                directory: None,
                business_logs: true,
            },
        ))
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
