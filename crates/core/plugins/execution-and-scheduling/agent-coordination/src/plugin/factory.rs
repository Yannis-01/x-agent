//! 逻辑所有者是稳定的，而它的 Cordis 组件各自保留 Service 名。
//!
//! 装配方（宿主程序）通过 [`Factory`] 挂载本 crate 的组件：先做归属检查，再把组件交给
//! Cordis。归属检查是接线检查，不是授权凭据——它拦住的是“把别的 L2 的组件挂到本插件名下”
//! 这类装配错误，而不是调用方身份。

use cordis_plugin_sdk::{Context, DisposeReport, FiberHandle, Plugin};
use std::io;

/// `agent_coordination` 逻辑插件的组件工厂。
pub struct Factory;

/// 一次已挂载的组件代次；丢弃句柄不会自动卸载，必须显式 [`Activation::deactivate`]。
pub struct Activation {
    /// Cordis 侧的一次挂载。
    handle: FiberHandle,
}

impl Factory {
    /// 返回本插件的逻辑插件描述符。
    pub fn descriptor(
        &self,
    ) -> &'static core_contracts::plugin_descriptor::LogicalPluginDescriptor {
        crate::DESCRIPTOR
    }

    /// 拒绝意外的跨 L2 装配。这是接线检查，不是授权凭据。
    ///
    /// 检查发生在 `prepare` 之前：归属不对的组件连配置准备都不会执行。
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
    /// 本代次的 Fiber 句柄，供装配方登记代次归属。
    pub fn fiber(&self) -> &FiberHandle {
        &self.handle
    }

    /// 卸载这一代组件，返回 Cordis 的清理报告。
    pub async fn deactivate(self) -> io::Result<DisposeReport> {
        self.handle.dispose().await.map_err(io::Error::other)
    }
}
