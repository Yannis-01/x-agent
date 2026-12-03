//! 管理本存储 crate 内组件的 Cordis 激活与生命周期。

use std::io;

use cordis_plugin_sdk::{Context, DisposeReport, FiberHandle, Plugin};
use core_contracts::plugin_descriptor::LogicalPluginDescriptor;

/// 挂载属于存储插件的组件。
pub struct Factory;

/// 持有一个已挂载存储组件的生命周期。
pub struct Activation {
    handle: FiberHandle,
}

impl Factory {
    /// 返回存储插件的逻辑描述符。
    pub fn descriptor(&self) -> &'static LogicalPluginDescriptor {
        crate::DESCRIPTOR
    }

    /// 准备配置或应用组件前，先检查组件是否属于本逻辑插件。
    pub async fn activate<P: Plugin>(
        &self,
        context: &Context,
        component: P,
        config: P::Config,
    ) -> io::Result<Activation> {
        let component_crate = std::any::type_name::<P>().split("::").next();
        if component_crate != crate::DESCRIPTOR.crate_name {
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
    /// 取得本次激活对应的 Cordis 生命周期句柄引用。
    pub fn fiber(&self) -> &FiberHandle {
        &self.handle
    }

    /// 停用本次激活，并等待清理完成。
    pub async fn deactivate(self) -> io::Result<DisposeReport> {
        self.handle.dispose().await.map_err(io::Error::other)
    }
}
