//! The logical owner is stable while its Cordis components retain their service names.
use cordis_plugin_sdk::{Context, DisposeReport, FiberHandle, Plugin};
use std::io;

/// 按逻辑插件归属装配组件的工厂。
pub struct Factory;
/// 一次装配及其 Fiber 句柄。
pub struct Activation {
    handle: FiberHandle,
}
impl Factory {
    /// 插件的逻辑描述符。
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
        let handle = context
            .plugin(component, config)
            .await
            .map_err(io::Error::other)?;
        Ok(Activation { handle })
    }
}
impl Activation {
    /// 本次装配的 Fiber 句柄。
    pub fn fiber(&self) -> &FiberHandle {
        &self.handle
    }
    /// 退役本次装配。
    pub async fn deactivate(self) -> io::Result<DisposeReport> {
        self.handle.dispose().await.map_err(io::Error::other)
    }
}
