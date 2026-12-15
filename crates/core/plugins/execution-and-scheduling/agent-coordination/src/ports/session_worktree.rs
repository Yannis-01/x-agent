//! 会话 worktree 服务到子代理隔离工作副本端口的适配器。
//!
//! 协同层只认 [`SubagentWorkspacePort`]：建副本、拿路径、收尾。真正做这些事的是会话的
//! `session-worktree` 服务（比对上下文、跑 `git worktree add`、传播本地配置、切换会话工作目录、
//! 收尾时按未提交变更决定保留还是删除）。本适配器把它的错误与结局翻译成端口形状：
//!
//! - `create` 直接转发 `create_worktree_session`，路径与分支从它返回的持久化记录里取；
//! - `release` 转发 `exit_worktree(Remove, discard_changes = false)`：无变更时目录与分支被删除
//!   （`Removed`），有未提交变更或未合并提交时服务拒绝删除并给出 `WriteConflict`，这里翻译成
//!   `Kept`——**有变更保留**是设计约定，不是失败。
//!
//! # 错误文案只留稳定分类
//!
//! `WorktreeError` 的若干变体带着本机路径或 git 的自由文本，而协同层错误对象可能进入工具载荷与
//! 日志。因此这里只把变体压成稳定名字（`invalid_input`、`write_conflict`、`git` 等），不转发原文。
//!
//! # 为什么是可选依赖
//!
//! 宿主没有挂载 `session-worktree` 时，协同插件用 [`agent_coordination_contracts::DisabledWorkspace`] 顶替：请求隔离的派发在
//! 任何会话动作之前被拒绝，未请求隔离的派发不受影响。这一点与任务运行时端口同一口径。

use std::sync::Arc;

use agent_coordination_contracts::{
    AgentCoordinationError, SubagentWorkspacePort, WorkspaceLease, WorkspaceRelease,
};
use context_management_contracts::session::service::SessionWorktreeService;
use context_management_contracts::session::session_worktree::{WorktreeError, WorktreeExitAction};
use core_contracts::SessionId;

use agent_coordination_contracts::subagent::BoxFuture;

/// 把会话的 worktree 服务适配成隔离工作副本端口。
///
/// 服务句柄以 `Arc` 共享：它要交给长期存活的执行层与在途 activation 表，生命周期比一次调用长得多。
pub struct SessionWorktreeWorkspace {
    /// 会话的 worktree 服务：建立、收尾与退出都经它。
    service: Arc<SessionWorktreeService>,
}

impl SessionWorktreeWorkspace {
    /// 用会话 worktree 的服务句柄构造适配器。
    ///
    /// 装配方在 `apply` 时取一次；服务缺席时改用 [`agent_coordination_contracts::DisabledWorkspace`]，不要构造本结构。
    pub fn new(service: Arc<SessionWorktreeService>) -> Self {
        Self { service }
    }
}

impl SubagentWorkspacePort for SessionWorktreeWorkspace {
    /// 服务在位即表示能力在场：它自己会按仓库、权限与磁盘状态决定单次建立是否成功。
    fn is_available(&self) -> bool {
        true
    }

    /// 见 [`SubagentWorkspacePort::create`]。
    fn create<'a>(
        &'a self,
        session_id: &'a SessionId,
    ) -> BoxFuture<'a, Result<WorkspaceLease, AgentCoordinationError>> {
        Box::pin(async move {
            let session = self
                .service
                .api
                .create_worktree_session(session_id, None)
                .await
                .map_err(|error| AgentCoordinationError::Internal {
                    detail: format!(
                        "the isolation worktree could not be created: {}",
                        worktree_code(&error)
                    ),
                })?;
            Ok(WorkspaceLease {
                session_id: session_id.clone(),
                path: session.persisted.worktree_path,
                branch: session.persisted.worktree_branch,
            })
        })
    }

    /// 见 [`SubagentWorkspacePort::release`]。
    fn release<'a>(
        &'a self,
        lease: &'a WorkspaceLease,
    ) -> BoxFuture<'a, Result<WorkspaceRelease, AgentCoordinationError>> {
        Box::pin(async move {
            // `discard_changes = false`：有未提交变更时服务拒绝删除（`WriteConflict`），
            // 那正对应“保留”，不在这里强行丢弃用户的工作。
            match self
                .service
                .api
                .exit_worktree(&lease.session_id, WorktreeExitAction::Remove, false)
                .await
            {
                Ok(_) => Ok(WorkspaceRelease::Removed),
                Err(WorktreeError::WriteConflict { .. }) => Ok(WorkspaceRelease::Kept),
                Err(error) => Err(AgentCoordinationError::Internal {
                    detail: format!(
                        "the isolation worktree could not be released: {}",
                        worktree_code(&error)
                    ),
                }),
            }
        })
    }
}

/// 把 worktree 错误压成稳定分类名：不转发可能带本机路径的自由文本。
fn worktree_code(error: &WorktreeError) -> &'static str {
    match error {
        WorktreeError::InvalidInput(_) => "invalid_input",
        WorktreeError::Unauthorized => "unauthorized",
        WorktreeError::NoActiveWorktree => "no_active_worktree",
        WorktreeError::WriteConflict { .. } => "write_conflict",
        WorktreeError::HookFailed(_) => "hook_failed",
        WorktreeError::Git(_) => "git",
        WorktreeError::Io(_) => "io",
    }
}

#[cfg(test)]
#[path = "../../tests/unit/ports/session_worktree/tests.rs"]
mod tests;
