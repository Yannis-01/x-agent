//! 由宿主激活或撤销一个 Cordis 插件代次。

use cordis_plugin_sdk::{Context, DisposeReport, FiberHandle};
use core_contracts::plugin_descriptor::LogicalPluginDescriptor;
use std::io;

/// 将 Runtime 安装到调用方指定的 Cordis 上下文。
#[derive(Default)]
pub struct Factory;

/// 保存当前代次的 Fiber 句柄，供宿主观测和退役。
pub struct Activation(FiberHandle);

impl Factory {
    /// 构造可供宿主挂载的插件工厂。
    pub const fn new() -> Self {
        Self
    }

    /// 返回当前工厂发布的逻辑插件描述。
    pub fn descriptor(&self) -> &'static LogicalPluginDescriptor {
        crate::DESCRIPTOR
    }

    /// 在目标上下文激活插件，返回此代次的控制句柄。
    pub async fn activate(self, context: &Context) -> io::Result<Activation> {
        context
            .plugin(self, None)
            .await
            .map(Activation)
            .map_err(io::Error::other)
    }
}

impl Activation {
    /// 获取用于查询本插件的目录标识。
    pub const fn plugin_id(&self) -> &'static str {
        crate::PLUGIN_ID
    }

    /// 访问框架提供的代次状态及生命周期接口。
    pub fn fiber(&self) -> &FiberHandle {
        &self.0
    }

    /// 撤销当前代次，等待框架收集所有退役回调的结果。
    pub async fn deactivate(self) -> io::Result<DisposeReport> {
        self.0.dispose().await.map_err(io::Error::other)
    }
}
