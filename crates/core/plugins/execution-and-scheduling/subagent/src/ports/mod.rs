//! 契约端口在本 crate 的实现与共享适配器的再导出。
//!
//! 端口本身属于契约（`subagent_contracts::ports`、`…::SubagentWorkspacePort`），本节放
//! **实现**或共享适配器的再导出：把宿主服务逐字段映射成端口形状。实现里不放业务逻辑——
//! 适配器只翻译形状。
//!
//! - [`TaskJobsRuntime`]：任务运行时端口 → 任务注册表（`task_jobs_contracts`）。实现在
//!   公共 crate `agent-task-jobs-adapter`（与 `agent_team` 插件共享同一份映射，先例
//!   `agent-plugin-http`），本模块只是再导出，插件内的 import 路径保持稳定。注册表是
//!   必需依赖，装配只装这一个实现，后台任务因此真的被登记与结算。
//! - [`session_worktree`]：隔离工作副本端口 → 会话的 worktree 服务。宿主没有挂载它时装配改用
//!   `DisabledWorkspace`：请求隔离的派发在任何会话动作之前被拒绝，未请求隔离的不受影响。

pub mod session_worktree;

pub use agent_task_jobs_adapter::TaskJobsRuntime;
pub use session_worktree::SessionWorktreeWorkspace;
