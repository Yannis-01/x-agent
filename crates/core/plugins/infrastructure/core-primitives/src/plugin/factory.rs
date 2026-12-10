//! The logical owner is stable while its Cordis components retain their service names.
use cordis_plugin_sdk::{Context, DisposeReport, FiberHandle, Plugin};
use std::io;

pub struct Factory;
pub struct Activation {
    handle: FiberHandle,
}
impl Factory {
    pub fn descriptor(
        &self,
    ) -> &'static core_contracts::plugin_descriptor::LogicalPluginDescriptor {
        crate::DESCRIPTOR
    }
    /// Mount the process launch context on behalf of the host.
    pub async fn activate_launch_context(
        &self,
        context: &Context,
        mode: core_runtime_services::LaunchMode,
    ) -> io::Result<Activation> {
        self.activate(context, crate::LaunchContextPlugin, mode)
            .await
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
    pub fn fiber(&self) -> &FiberHandle {
        &self.handle
    }
    pub async fn deactivate(self) -> io::Result<DisposeReport> {
        self.handle.dispose().await.map_err(io::Error::other)
    }
}
