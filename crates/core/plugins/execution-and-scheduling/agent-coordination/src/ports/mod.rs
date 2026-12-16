//! 契约端口在本 crate 的实现。
//!
//! 端口本身属于契约（`agent_coordination_contracts::ports`、`…::SubagentWorkspacePort`），本节放
//! **实现**：把宿主服务逐字段映射成端口形状。实现里不放业务逻辑——适配器只翻译形状，所以它们不
//! 属于 [`crate::team`] 或 [`crate::subagent`]。
//!
//! - [`task_jobs`]：任务运行时端口 → 任务注册表（`task_jobs_contracts`）。注册表是必需依赖，装配
//!   只装这一个实现，后台任务因此真的被登记与结算。
//! - [`session_worktree`]：隔离工作副本端口 → 会话的 worktree 服务。宿主没有挂载它时装配改用
//!   `DisabledWorkspace`：请求隔离的派发在任何会话动作之前被拒绝，未请求隔离的不受影响。

pub mod session_worktree;
pub mod task_jobs;

pub use session_worktree::SessionWorktreeWorkspace;
pub use task_jobs::TaskJobsRuntime;
