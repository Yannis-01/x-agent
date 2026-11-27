//! The logical owner is stable while its Cordis components retain their service names.
use cordis_plugin_sdk::{Context, DisposeReport, FiberHandle, Plugin, PreparedPlugin};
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
        let prepared = PreparedPlugin::prepare(component, config).map_err(io::Error::other)?;
        let handle = context.spawn(prepared).await.map_err(io::Error::other)?;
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
