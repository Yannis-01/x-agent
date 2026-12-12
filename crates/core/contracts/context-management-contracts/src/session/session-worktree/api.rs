//! session-worktree 的业务 trait 接口。

use crate::BoxFuture;
use crate::SessionId;
use crate::session::session_worktree::{
    PersistedWorktreeSession, WorktreeError, WorktreeExitAction, WorktreeExitResponse,
    WorktreeSession,
};

/// session-worktree 的业务接口，提供会话级 git worktree 的创建、退出与清理。
pub trait SessionWorktreeApi: Send + Sync {
    /// 为会话创建 worktree（hook 优先，失败回退 `git worktree add`，目录权限 0o700）并将会话工作目录切换进去；原目录、原分支与 HEAD 记入返回值，状态经 `set_session_meta` 落盘。
    /// # 参数
    /// - `session_id`：目标会话 ID。
    /// - `name`：worktree 名称（命名来源）；`None` 时由实现生成。
    /// # 返回值
    /// worktree 会话信息，含 worktree 路径与分支、原目录、原分支与 HEAD、创建耗时等。hook 与 git 回退均失败时返回 `WorktreeError`，此时不创建 worktree 也不切换目录。
    fn create_worktree_session<'a>(
        &'a self,
        session_id: &'a SessionId,
        name: Option<String>,
    ) -> BoxFuture<'a, Result<WorktreeSession, WorktreeError>>;

    /// 退出 worktree：会话切回原目录并清缓存，`Keep` 保留 worktree 目录与分支，`Remove` 删除两者并清理关联的 tmux 会话。
    /// # 参数
    /// - `session_id`：目标会话 ID。
    /// - `action`：退出动作，`Keep` 保留 worktree，`Remove` 移除 worktree。
    /// - `discard_changes`：仅 `Remove` 生效：`true` 丢弃未提交文件与未合并提交后执行删除；`false` 且存在变更时拒绝删除。
    /// # 返回值
    /// 退出响应，含动作、恢复的原目录、worktree 路径、被清理的 tmux 会话名、`Remove` 模式丢弃的文件数与提交数及说明信息。
    /// 会话没有活动 worktree 返回 `NoActiveWorktree`；`Remove` 时存在变更未确认丢弃、或 git 状态无法核验（fail-closed，0/0 变更同样拒绝）返回 `WriteConflict`；入参非法返回 `InvalidInput`。
    fn exit_worktree<'a>(
        &'a self,
        session_id: &'a SessionId,
        action: WorktreeExitAction,
        discard_changes: bool,
    ) -> BoxFuture<'a, Result<WorktreeExitResponse, WorktreeError>>;

    /// 周期清理陈旧 worktree：仅匹配抛弃式 slug 模式（如 `agent-a*`、`wf_*`）的目录，绝不触碰用户命名 worktree，并跳过活跃会话正在使用的路径。
    /// # 返回值
    /// 成功返回 `Ok(())`；Git 扫描/删除或 I/O 失败时返回 `WorktreeError`（`Git` / `Io`），由定时任务调用方按 warn 降级并跳过本轮。
    fn cleanup_stale_worktrees(&self) -> BoxFuture<'_, Result<(), WorktreeError>>;

    /// 解析 PR 引用：识别 GitHub 风格 URL（`/pull/N`）、`#N` 短格式或纯 PR 编号。
    /// # 参数
    /// - `input`：用户输入的 `--worktree` 参数文本（名称或 PR 引用）。
    /// # 返回值
    /// `Ok(Some(n))`：解析出的 PR 编号；`Ok(None)`：不是 PR 引用（视为普通名称）；`Err(WorktreeError::InvalidInput)`：输入无法解析。
    fn parse_pr_reference(&self, input: &str) -> Result<Option<u32>, WorktreeError>;

    /// 查询会话当前激活中的 worktree（无活动 worktree 返回 `Ok(None)`）。
    fn active_worktree<'a>(
        &'a self,
        _session_id: &'a SessionId,
    ) -> BoxFuture<'a, Result<Option<PersistedWorktreeSession>, WorktreeError>> {
        Box::pin(async move { Ok(None) })
    }
}
