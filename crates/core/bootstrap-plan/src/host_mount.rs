//! 宿主装配钩子及其可见上下文。
//!
//! [`HostMount`] 由可信宿主实现，在 [`AssemblyContext`] 内执行挂载动作。钩子签名
//! 必须能命名同一个上下文类型，而计划条目又要脱离运行时 crate 独立描述和排序，
//! 因此上下文与钩子一起由 plan crate 发布。

use codeagent_plugin_plugin_framework::BuiltinRuntime;
use cordis_rs::{FiberHandle, Plugin, Service, ServiceLookupError, ServiceRef};
use core_assembly::PlanEntry;
use core_contracts::PluginId;
use std::{future::Future, io, path::Path, pin::Pin, sync::Arc};

/// 宿主在装配阶段追加插件的钩子。
///
/// `mount` 在 [`AssemblyContext`] 的生命周期内异步执行；返回错误会沿用启动失败路径，
/// 逆序关停已挂载插件并发布 `RuntimeUnavailable`。
pub trait HostMount: Send {
    fn mount<'a>(
        self: Box<Self>,
        context: &'a mut AssemblyContext<'_>,
    ) -> Pin<Box<dyn Future<Output = io::Result<()>> + Send + 'a>>;
}

/// 宿主提交的计划条目及其挂载动作。
pub struct HostMountEntry {
    /// 条目声明插件 ID、发布的服务与必需依赖。
    pub entry: PlanEntry,
    /// 计划排到该条目时执行的挂载动作。
    pub mount: Box<dyn HostMount>,
    /// 替换条目要卸载的默认插件 ID；追加条目为 `None`。
    pub replacement: Option<PluginId>,
}

/// 宿主装配钩子可见的上下文；不暴露 bootstrap 私有的运行时实现。
pub struct AssemblyContext<'a> {
    runtime: &'a mut BuiltinRuntime,
    data_dir: &'a Path,
}

impl<'a> AssemblyContext<'a> {
    /// 用运行时句柄和数据目录构造宿主上下文。
    pub fn new(runtime: &'a mut BuiltinRuntime, data_dir: &'a Path) -> Self {
        Self { runtime, data_dir }
    }

    /// 挂载一个受信任插件。返回的句柄可用于等待就绪或在装配失败时退役。
    pub async fn mount<P: Plugin>(
        &mut self,
        id: PluginId,
        plugin: P,
        config: P::Config,
    ) -> io::Result<Arc<FiberHandle>> {
        self.runtime.mount_handle(id, plugin, config).await
    }

    /// 卸载一个受信任插件；返回 `false` 表示该 ID 当前没有已挂载的插件。
    pub async fn unmount(&mut self, id: &PluginId) -> io::Result<bool> {
        self.runtime.unmount(id).await
    }

    /// 读取已经发布的类型化服务。服务访问遵守 Cordis 的作用域与退役规则。
    pub fn get<S: Service>(&self) -> Result<ServiceRef<S>, ServiceLookupError> {
        self.runtime.context().get::<S>()
    }

    /// 本次启动的数据目录。
    pub fn data_dir(&self) -> &Path {
        self.data_dir
    }
}
