//! Lifecycle entry point for Agent Runtime V2.
use cordis_plugin_sdk::{Context, DisposeReport, FiberHandle, Plugin};
use std::io;

pub mod factory;

pub struct Activation {
    plugin_id: &'static str,
    handle: Option<FiberHandle>,
}

impl Activation {
    fn from_handle(handle: FiberHandle) -> Self {
        Self { plugin_id: crate::PLUGIN_ID, handle: Some(handle) }
    }

    pub const fn metadata() -> Self {
        Self { plugin_id: crate::PLUGIN_ID, handle: None }
    }

    pub const fn plugin_id(&self) -> &'static str {
        self.plugin_id
    }

    pub fn fiber(&self) -> Option<&FiberHandle> {
        self.handle.as_ref()
    }

    pub async fn deactivate(self) -> io::Result<DisposeReport> {
        match self.handle {
            Some(handle) => handle.dispose().await.map_err(io::Error::other),
            None => Err(io::Error::new(
                io::ErrorKind::NotConnected,
                "activation has no Cordis fiber",
            )),
        }
    }
}

pub struct Factory;

impl Factory {
    pub const fn new() -> Self {
        Self
    }

    pub const fn activation(&self) -> Activation {
        Activation::metadata()
    }

    pub const fn descriptor(
        &self,
    ) -> &'static core_contracts::plugin_descriptor::LogicalPluginDescriptor {
        crate::DESCRIPTOR
    }

    /// Activate a Cordis component owned by this logical plugin.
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
        Ok(Activation::from_handle(handle))
    }
}

impl Default for Factory {
    fn default() -> Self {
        Self::new()
    }
}
