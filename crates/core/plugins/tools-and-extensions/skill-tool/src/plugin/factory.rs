//! The logical owner is stable while its Cordis components retain their service names.
use cordis_plugin_sdk::{Context, DisposeReport, FiberHandle, Plugin};
use std::io;

/// 插件的工厂：宿主通过它取得插件的描述并创建插件。
pub struct Factory;
/// 一次激活的结果：保存插件的纤程句柄，用它停用插件。
pub struct Activation {
    handle: FiberHandle,
}
impl Factory {
    /// 插件的描述，例如编号、名称和依赖。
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
    /// 插件纤程的句柄。
    pub fn fiber(&self) -> &FiberHandle {
        &self.handle
    }
    /// 停用插件，并等待它清理完毕。
    pub async fn deactivate(self) -> io::Result<DisposeReport> {
        self.handle.dispose().await.map_err(io::Error::other)
    }
}
