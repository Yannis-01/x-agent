//! 任务事件的出口与插件入口。
//!
//! `task.*` 领域事件类型定义在契约仓，这里重导出以保持既有导入路径不变。

use super::registry::TaskJobsRegistry;
use context_management_contracts::session::service::session::events::SessionClosedEvent;
use cordis_plugin_sdk::{InjectSpec, Listener, ListenerOptions, Plugin, PluginRunContext, Service};
use std::{convert::Infallible, path::PathBuf, time::Duration};
use task_jobs_contracts::TaskJobs;
use task_jobs_contracts::TaskJobsConfig;

pub use task_jobs_contracts::{
    TaskNotification, TaskNotificationProperties, TaskProgress, TaskProgressProperties,
    TaskStarted, TaskStartedProperties,
};

/// 插件配置：注册表参数、输出根目录与事件出口。
pub struct TaskJobsPluginConfig {
    pub activity: super::registry::JobActivity,
    /// 后台能力总开关。
    pub enabled: bool,
    pub max_running_per_session: usize,
    pub output_limit: u64,
    pub termination_grace: Duration,
    pub output_root: PathBuf,
    /// 事件出口；宿主把它接到事件总线，测试可以注入收集器。
    pub events: task_jobs_contracts::JobEvents,
}

impl TaskJobsPluginConfig {
    fn registry_config(&self) -> TaskJobsConfig {
        TaskJobsConfig {
            enabled: self.enabled,
            max_running_per_session: self.max_running_per_session,
            output_limit: self.output_limit,
            termination_grace: self.termination_grace,
            output_root: self.output_root.clone(),
        }
    }
}

/// 发布任务注册表的插件。
pub struct TaskJobsPlugin;

impl Plugin for TaskJobsPlugin {
    type Config = TaskJobsPluginConfig;
    type Input = TaskJobsPluginConfig;
    type PrepareError = Infallible;
    type ApplyError = cordis_plugin_sdk::ResourceError;

    fn name(&self) -> &str {
        <super::record::TaskJobsService as Service>::NAME
    }

    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(config)
    }

    fn inject(&self, _input: &Self::Input) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(
        &self,
        context: PluginRunContext,
        config: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        let registry = std::sync::Arc::new(TaskJobsRegistry::new(
            config.registry_config(),
            config.events.clone(),
        ));
        config.activity.bind(&registry);
        let retired = registry.clone();
        context.defer("task-jobs", move || async move {
            retired.shutdown();
            Ok::<(), std::convert::Infallible>(())
        })?;
        let closed = registry.clone();
        context.on(
            Listener::<SessionClosedEvent>::observer_sync(move |_, payload| {
                closed.cleanup_session(&payload.session_id);
                Ok(())
            })
            .options(ListenerOptions::global()),
        )?;
        context.provide(std::sync::Arc::new(super::record::TaskJobsService::new(
            registry,
        )))?;
        Ok(())
    }
}
