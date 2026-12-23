//! 逻辑插件的工厂与停用句柄；归属检查只用于发现错误装配，不是授权凭据。

use cordis_plugin_sdk::{Context, DisposeReport, FiberHandle, Plugin};
use std::io;

/// perf 监控插件的工厂。
pub struct Factory;

/// 一次挂载的句柄；停用后返回清理报告。
pub struct Activation {
    handle: FiberHandle,
}

impl Factory {
    /// 本逻辑插件在 Core 插件清单中的目录项。
    pub fn descriptor(
        &self,
    ) -> &'static core_contracts::plugin_descriptor::LogicalPluginDescriptor {
        crate::DESCRIPTOR
    }

    /// 挂载本逻辑插件的一个组件；组件必须属于本逻辑插件。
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
    /// 被挂载组件的 Fiber 句柄。
    pub fn fiber(&self) -> &FiberHandle {
        &self.handle
    }

    /// 停用组件并返回清理报告。
    pub async fn deactivate(self) -> io::Result<DisposeReport> {
        self.handle.dispose().await.map_err(io::Error::other)
    }
}
