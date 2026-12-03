//! //! 逻辑所有者是稳定的，而它的 Cordis 组件各自保留 Service 名。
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
    /// /// 拒绝意外的跨 L2 装配。这是接线检查，不是授权凭据。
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
