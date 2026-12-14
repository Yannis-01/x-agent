use std::io;

use cordis_plugin_sdk::{Context, DisposeReport, FiberHandle, Plugin};
use core_contracts::plugin_descriptor::LogicalPluginDescriptor;

/// Activates the Cordis implementation of the logical system command plugin.
pub struct Factory;

/// Holds the exact activation for controlled deactivation.
pub struct Activation {
    handle: FiberHandle,
}

impl Factory {
    /// Return the logical plugin descriptor.
    pub fn descriptor(&self) -> &'static LogicalPluginDescriptor {
        crate::DESCRIPTOR
    }

    /// Mount a component belonging to this crate.
    pub async fn activate<P: Plugin>(
        &self,
        context: &Context,
        component: P,
        config: P::Config,
    ) -> io::Result<Activation> {
        let source = std::any::type_name::<P>().split("::").next();
        if source != crate::DESCRIPTOR.crate_name {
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
    /// Inspect the mounted generation.
    pub fn fiber(&self) -> &FiberHandle {
        &self.handle
    }

    /// Stop the plugin and await its Cordis cleanup report.
    pub async fn deactivate(self) -> io::Result<DisposeReport> {
        self.handle.dispose().await.map_err(io::Error::other)
    }
}
