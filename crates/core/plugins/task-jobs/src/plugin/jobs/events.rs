//! 任务事件的出口与插件入口。
//!
//! `task.*` 领域事件类型定义在契约仓，这里重导出以保持既有导入路径不变。

use super::registry::TaskJobsRegistry;
use context_management_contracts::session::service::session::events::SessionClosedEvent;
use context_management_contracts::session::session::events::SessionClosedPayload;
use context_management_contracts::{EventEnvelope, SessionEventEnvelope};
use cordis_plugin_sdk::{InjectSpec, Listener, ListenerOptions, Plugin, PluginRunContext, Service};
use core_runtime_services::http_server::HttpServerService;
use core_runtime_services::public_events::PublicEventMappingService;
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
    type ApplyError = std::io::Error;

    fn name(&self) -> &str {
        <super::record::TaskJobsService as Service>::NAME
    }

    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(config)
    }

    fn inject(&self, _input: &Self::Input) -> InjectSpec {
        // HTTP 服务与公开事件登记服务都是可选依赖：前者挂载后登记本代次的任务接口，
        // 后者挂载后登记任务事件的公开投影；缺席时只发布注册表。
        InjectSpec::none()
            .optional::<HttpServerService>()
            .optional::<PublicEventMappingService>()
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
        context
            .defer("task-jobs", move || async move {
                retired.shutdown();
                Ok::<(), std::convert::Infallible>(())
            })
            .map_err(std::io::Error::other)?;
        let closed = registry.clone();
        context
            .on(Listener::<SessionClosedEvent>::observer_sync(
                move |_, envelope: EventEnvelope<SessionClosedPayload>| {
                    closed.cleanup_session(&envelope.session_id());
                    Ok(())
                },
            )
            .options(ListenerOptions::global()))
            .map_err(std::io::Error::other)?;
        let service = std::sync::Arc::new(super::record::TaskJobsService::new(registry));
        context
            .provide(service.clone())
            .map_err(std::io::Error::other)?;
        // 传输适配器在场时登记任务事件的公开投影；适配器缺席不影响注册表服务本身。
        if let Ok(registry) = context.service_snapshot::<PublicEventMappingService>() {
            super::public_events::register(&context, &registry)?;
        }
        // 路由随当前代次登记；HTTP 服务缺席时只发布注册表，登记失败则阻止激活。
        if let Ok(http) = context.service_snapshot::<HttpServerService>() {
            let registrar = http.registrar_for(&context)?;
            crate::http::register(&context, &registrar, service.as_ref().clone())?;
        }
        Ok(())
    }
}
