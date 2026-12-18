//! Cordis 适配入口 `LightweightMemoryMonitorPlugin` 及其装配组件。
//! 采样启用时，激活依次采集启动边界点、登记指标回调、发布服务并启动定时任务；
//! 退役依次停止定时任务、采集退出边界点、等待一次导出读取、撤销登记。采样关闭时只发布服务。

pub mod config;
pub(crate) mod counter;
pub(crate) mod factory;
pub(crate) mod metrics;
pub(crate) mod service;
pub(crate) mod task;

use crate::collector::{DEFAULT_COLLECT_TIMEOUT, MemoryCollector};
use crate::plugin::config::MemoryMonitorConfig;
use crate::plugin::counter::ActiveSessionCounter;
use crate::plugin::metrics::{MetricsRegistrar, role_for};
use crate::plugin::service::StoreView;
use crate::plugin::task::{collect_boundary, run_sampling_loop, wait_for_export};
use crate::store::MemorySampleStore;
use cordis_plugin_sdk::{InjectSpec, Plugin, PluginRunContext, Service as _};
use core_runtime_services::launch_mode;
use lightweight_memory_monitor_contracts::LifecycleTrigger;
use lightweight_memory_monitor_contracts::services::MemorySamplingService;
use observability_service_contracts::services::{
    CurrentValueRegistrationService, OperationQueryService,
};
use std::{convert::Infallible, io, sync::Arc};

/// 轻量内存监控插件。每个实例对应一个挂载代次，有自己的样本存储；装配方可以保留只读句柄。
pub struct LightweightMemoryMonitorPlugin {
    store: MemorySampleStore,
}

impl Default for LightweightMemoryMonitorPlugin {
    fn default() -> Self {
        Self::new()
    }
}

impl LightweightMemoryMonitorPlugin {
    /// 新建一个带空样本存储的插件实例。
    pub fn new() -> Self {
        Self {
            store: MemorySampleStore::new(),
        }
    }

    /// 本实例的只读样本存储；插件退役后仍可读取退役前的样本。
    pub fn store(&self) -> &MemorySampleStore {
        &self.store
    }
}

impl Plugin for LightweightMemoryMonitorPlugin {
    /// 挂载配置；激活时再以环境变量覆盖其中的默认值。
    type Config = MemoryMonitorConfig;
    type Input = MemoryMonitorConfig;
    type PrepareError = crate::plugin::config::ConfigError;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        MemorySamplingService::NAME
    }

    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        config.validate()?;
        Ok(config)
    }

    /// 当前值登记服务是必需依赖：没有它指标无法导出，插件不启动。
    /// 未结束操作清单与启动方式是可选依赖：缺席时活跃会话数缺席、角色按交互式启动取值。
    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none()
            .require::<CurrentValueRegistrationService>()
            .optional::<OperationQueryService>()
            .optional::<core_runtime_services::LaunchContextService>()
    }

    async fn apply(
        &self,
        context: PluginRunContext,
        _config: &Self::Input,
    ) -> Result<(), io::Error> {
        let config = MemoryMonitorConfig::from_environment().map_err(io::Error::other)?;
        let store = self.store.clone();
        let view = Arc::new(MemorySamplingService::new(StoreView::new(
            store.clone(),
            context.cancellation(),
        )));
        if !config.sampling_enabled {
            // 采样关闭：不初始化读取器、不采集边界点、不登记回调，只发布服务。
            context.provide(view).map_err(io::Error::other)?;
            let writer = store.writer();
            context
                .defer("memory sample store owner", move || {
                    let _writer = writer;
                    async move { Ok::<_, Infallible>(()) }
                })
                .map_err(io::Error::other)?;
            return Ok(());
        }

        let sessions =
            ActiveSessionCounter::new(context.service_snapshot::<OperationQueryService>().ok());
        let host_reader = config
            .host_memory_enabled
            .then(crate::platform::host_memory_reader);
        let collector = Arc::new(MemoryCollector::new(
            crate::platform::self_memory_reader(),
            host_reader,
            Box::new(sessions),
            DEFAULT_COLLECT_TIMEOUT,
        ));
        // 1. 启动边界点：在登记回调与启动定时任务之前采集。
        if let Some(sample) = collect_boundary(&collector, LifecycleTrigger::Startup).await {
            store.writer().push_lifecycle(sample);
        }
        // 2. 指标回调。
        let registrations =
            MetricsRegistrar::register(&context, store.clone(), role_for(launch_mode(&context)))
                .map_err(io::Error::other)?;
        // 3. 样本查询服务。
        context.provide(view).map_err(io::Error::other)?;
        // 4. 定时采样任务；退役流程经停止通道让它退出。
        let (stop, mut stopped) = tokio::sync::watch::channel(false);
        let task = context
            .spawn_task(run_sampling_loop(
                Arc::clone(&collector),
                store.writer(),
                config.sampling_interval,
                async move {
                    let _ = stopped.wait_for(|stopped| *stopped).await;
                },
            ))
            .map_err(io::Error::other)?;
        // 5. 退役：先让采样任务停止并等它结束，保证此后只有退役流程写入。
        let interval = config.sampling_interval;
        context
            .defer("memory monitor retirement", move || {
                let collector = Arc::clone(&collector);
                async move {
                    let _ = stop.send(true);
                    let _ = tokio::time::timeout(interval, task.join()).await;
                    if let Some(sample) =
                        collect_boundary(&collector, LifecycleTrigger::Shutdown).await
                    {
                        store.writer().push_lifecycle(sample);
                    }
                    wait_for_export(&store, interval).await;
                    drop(registrations);
                    Ok::<_, Infallible>(())
                }
            })
            .map_err(io::Error::other)?;
        Ok(())
    }
}

#[cfg(test)]
#[path = "../tests/unit/plugin/tests.rs"]
mod tests;
