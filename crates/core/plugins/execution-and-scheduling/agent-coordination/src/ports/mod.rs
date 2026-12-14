//! 任务运行时端口（`agent_coordination_contracts::ports::TaskRuntimePort`）的实现。
//!
//! 端口本身属于契约（`agent_coordination_contracts::ports`），本节放**实现**：[`task_jobs`] 把
//! 端口逐字段映射到任务注册表（`task_jobs_contracts::TaskJobs`）。注册表服务是必需依赖，装配
//! （[`crate::plugin`]）只装这一个实现，后台任务因此真的被登记与结算。
//!
//! 实现里不放业务逻辑：适配器只翻译形状，所以它不属于 [`crate::team`] 或 [`crate::subagent`]。
//! 契约仍保留 `is_available` 供端口自述能力，本实现恒为 `true`——被构造出来本身就是"注册表在位"
//! 的证据。

pub mod task_jobs;

pub use task_jobs::TaskJobsRuntime;
