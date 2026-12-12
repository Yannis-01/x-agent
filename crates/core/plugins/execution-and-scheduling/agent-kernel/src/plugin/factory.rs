//! 由宿主激活或撤销一个 AgentKernel Cordis 代次。
//!
//! 适配器约定把工厂放在 `src/plugin/factory.rs`：类型定义和代次控制在这里，
//! `src/plugin.rs` 只保留 `Plugin` 实现和对外导出。

use cordis_plugin_sdk::{Context, DisposeReport, FiberHandle};
use core_contracts::plugin_descriptor::LogicalPluginDescriptor;
use std::io;

/// 把 AgentKernel 安装到调用方指定的 Cordis 上下文；p4 代次只发布 RunStore。
#[derive(Default)]
pub struct AgentKernelPlugin;

/// 保存当前代次的 Fiber 句柄，供宿主观测和退役。
pub struct Activation(FiberHandle);

impl AgentKernelPlugin {
    /// 构造可供宿主挂载的 AgentKernel 插件。
    pub const fn new() -> Self {
        Self
    }

    /// 返回当前插件发布的逻辑插件描述。
    pub fn descriptor(&self) -> &'static LogicalPluginDescriptor {
        crate::DESCRIPTOR
    }

    /// 在目标上下文激活插件，返回此代次的控制句柄。
    pub async fn activate(self, context: &Context) -> io::Result<Activation> {
        context
            .plugin(self, ())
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
