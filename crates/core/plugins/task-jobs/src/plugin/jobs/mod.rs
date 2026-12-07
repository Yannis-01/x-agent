//! 任务注册表：长耗时工作脱离对话轮次后的登记、观察与终止。
//!
//! 注册表只持有状态、输出文件、终止入口与事件出口，不执行任务本身：执行资源归各
//! 生产方。它以 [`task_jobs_contracts::TaskJobs`] 端口对外，事件经装配方注入的出口发布，插件本身不接触
//! 传输层。

mod archive;
mod events;
mod output;
mod record;
mod registry;
mod tools;

pub use events::{
    TaskJobsPlugin, TaskJobsPluginConfig, TaskNotification, TaskNotificationProperties,
    TaskProgress, TaskProgressProperties, TaskStarted, TaskStartedProperties, TaskSubagentIdle,
    TaskSubagentIdleProperties,
};
pub use record::TaskJobsService;
pub use registry::TaskJobsRegistry;
pub use tools::{TASK_OUTPUT_TOOL_NAME, TASK_STOP_TOOL_NAME, TaskTools};
