//! 任务事件的传输投影与插件入口。
//!
//! 注册表只产出 [`JobEvent`]；这里定义与 JimmyLam2 契约对齐的 `task.*` 领域事件
//! 类型，并把注册表事件投影上去。业务插件不接触 SSE 类型，映射到通知由装配方完成。

use super::registry::TaskJobsRegistry;
use context_management_contracts::session::service::session::events::SessionClosedEvent;
use cordis_plugin_sdk::{InjectSpec, Listener, ListenerOptions, Plugin, PluginRunContext, Service};
use serde::Serialize;
use std::{convert::Infallible, path::PathBuf, time::Duration};
use task_jobs_contracts::TaskJobs;
use task_jobs_contracts::TaskJobsConfig;

/// `task.started` 的属性，字段与 `core_wire::events::task::EventTaskStartedProperties` 对齐。
#[derive(Clone, Debug, Serialize)]
pub struct TaskStartedProperties {
    #[serde(rename = "sessionID")]
    pub session_id: String,
    pub task_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent_type: Option<String>,
    pub description: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_use_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub task_type: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub workflow_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prompt: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub turn_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent_agent_id: Option<String>,
}

impl TaskStartedProperties {
    pub const EVENT_TYPE: &'static str = "task.started";
}

/// `task.started` 领域事件。
#[derive(Clone, Debug)]
pub struct TaskStarted {
    pub properties: TaskStartedProperties,
}

impl cordis_plugin_sdk::Event for TaskStarted {
    const NAME: &'static str = "task.started";
    type Args = TaskStartedProperties;
    type Output = ();
}

/// `task.progress` 的属性。
#[derive(Clone, Debug, Serialize)]
pub struct TaskProgressProperties {
    #[serde(rename = "sessionID")]
    pub session_id: String,
    pub task_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent_type: Option<String>,
    pub description: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_use_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub usage: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_tool_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
}

impl TaskProgressProperties {
    pub const EVENT_TYPE: &'static str = "task.progress";
}

/// `task.progress` 领域事件。
#[derive(Clone, Debug)]
pub struct TaskProgress {
    pub properties: TaskProgressProperties,
}

impl cordis_plugin_sdk::Event for TaskProgress {
    const NAME: &'static str = "task.progress";
    type Args = TaskProgressProperties;
    type Output = ();
}

/// `task.notification` 的属性。`status` 取 completed / failed / stopped。
#[derive(Clone, Debug, Serialize)]
pub struct TaskNotificationProperties {
    #[serde(rename = "sessionID")]
    pub session_id: String,
    pub task_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent_type: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_use_id: Option<String>,
    pub status: String,
    pub output_file: String,
    pub summary: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub usage: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub foreground: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cancelled: Option<bool>,
}

impl TaskNotificationProperties {
    pub const EVENT_TYPE: &'static str = "task.notification";
}

/// `task.notification` 领域事件。
#[derive(Clone, Debug)]
pub struct TaskNotification {
    pub properties: TaskNotificationProperties,
}

impl cordis_plugin_sdk::Event for TaskNotification {
    const NAME: &'static str = "task.notification";
    type Args = TaskNotificationProperties;
    type Output = ();
}

/// `task.subagent_idle` 的属性。
#[derive(Clone, Debug, Serialize)]
pub struct TaskSubagentIdleProperties {
    #[serde(rename = "sessionID")]
    pub session_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent_session_id: Option<String>,
    pub running_subagents: f64,
}

impl TaskSubagentIdleProperties {
    pub const EVENT_TYPE: &'static str = "task.subagent_idle";
}

/// `task.subagent_idle` 领域事件。
#[derive(Clone, Debug)]
pub struct TaskSubagentIdle {
    pub properties: TaskSubagentIdleProperties,
}

impl cordis_plugin_sdk::Event for TaskSubagentIdle {
    const NAME: &'static str = "task.subagent_idle";
    type Args = TaskSubagentIdleProperties;
    type Output = ();
}

/// 插件配置：注册表参数、输出根目录与事件出口。
pub struct TaskJobsPluginConfig {
    pub max_running_per_session: usize,
    pub output_limit: u64,
    pub termination_grace: Duration,
    pub output_root: PathBuf,
    /// 运行归档根目录。
    pub archive_root: PathBuf,
    /// 恢复候选保留期。
    pub recovery_grace_period: Duration,
    /// 事件出口；宿主把它接到事件总线，测试可以注入收集器。
    pub events: task_jobs_contracts::JobEvents,
}

impl TaskJobsPluginConfig {
    fn registry_config(&self) -> TaskJobsConfig {
        TaskJobsConfig {
            max_running_per_session: self.max_running_per_session,
            output_limit: self.output_limit,
            termination_grace: self.termination_grace,
            output_root: self.output_root.clone(),
            archive_root: self.archive_root.clone(),
            recovery_grace_period: self.recovery_grace_period,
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
