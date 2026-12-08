//! 逻辑所有者是稳定的，而它的 Cordis 组件各自保留 Service 名。
use cordis_plugin_sdk::{Context, DisposeReport, FiberHandle, Plugin};
use std::io;

/// 把属于本逻辑插件的 Cordis 组件装进运行时的工厂。
pub struct Factory;

/// 一次装配留下的句柄，用它查看或结束这个组件。
pub struct Activation {
    handle: FiberHandle,
}

impl Factory {
    /// 这个工厂负责的逻辑插件的描述符。
    pub fn descriptor(
        &self,
    ) -> &'static core_contracts::plugin_descriptor::LogicalPluginDescriptor {
        crate::DESCRIPTOR
    }

    /// 拒绝意外的跨 L2 装配。这是接线检查，不是授权凭据。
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
    /// 已装配组件的句柄。
    pub fn fiber(&self) -> &FiberHandle {
        &self.handle
    }

    /// 卸载这个组件，返回框架的清理报告。
    pub async fn deactivate(self) -> io::Result<DisposeReport> {
        self.handle.dispose().await.map_err(io::Error::other)
    }
}
