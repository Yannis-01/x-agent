//! The logical owner is stable while its Cordis components retain their service names.
use std::io;

use cordis_plugin_sdk::{Context, DisposeReport, FiberHandle, Plugin};

/// Factory and ownership guard for one mounted plugin generation.
pub struct Factory;

/// Handle to one mounted generation.
pub struct Activation {
    handle: FiberHandle,
}

impl Factory {
    /// This plugin's catalog descriptor.
    pub fn descriptor(
        &self,
    ) -> &'static core_contracts::plugin_descriptor::LogicalPluginDescriptor {
        crate::DESCRIPTOR
    }

    /// Mount a component after checking it belongs to this logical plugin.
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
    /// The mounted fiber handle.
    pub fn fiber(&self) -> &FiberHandle {
        &self.handle
    }

    /// Dispose the mounted generation.
    pub async fn deactivate(self) -> io::Result<DisposeReport> {
        self.handle.dispose().await.map_err(io::Error::other)
    }
}
