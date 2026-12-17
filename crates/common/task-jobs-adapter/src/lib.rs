//! 任务运行时端口的公共适配器：把协同层端口逐字段映射到任务注册表
//! （`task_jobs_contracts::TaskJobs`）。
//!
//! 适配器由 `subagent` 与 `agent_team` 两个插件以 path 依赖共享（先例：
//! `agent-plugin-http`）：同一份非平凡的映射逻辑（登记、取消融合、输出模式、停止
//! 语义）不复制两份，避免漂移。契约类型来自 `subagent-contracts` 的
//! [`subagent_contracts::ports`]——端口形状两侧共用；登记簿类型来自
//! `task-jobs-contracts`。
//!
//! 适配器内部没有可变状态，可以按任意次数克隆/共享。映射取舍的完整说明见
//! [`task_jobs`] 模块文档。

#![warn(missing_docs)]
#![forbid(unsafe_code)]

mod task_jobs;

/// 子代理与团队诊断事件共用的日志 target；宿主按它把日志归入 Agent Runtime 的滚动文件。
pub const LOG_TARGET: &str = "codeagent_task_jobs_adapter";

pub use task_jobs::TaskJobsRuntime;
