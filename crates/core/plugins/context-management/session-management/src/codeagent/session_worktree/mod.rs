//! 会话级 Git Worktree 编排模块（消费 `git-contracts`，进退/恢复时同步更新会话当前工作目录
//! 与 `SessionMetaService`，并广播 `session/cwd_change`、`session/worktree_enter`、`session/worktree_exit`）。
//! Worktree 进入/退出/恢复只改变运行时当前目录，发出的 `session/cwd_change` 载荷 `kind` 为
//! `RuntimeDirectory`，与 `cd` 的 `SessionDirectory` 区分。

pub mod config;
pub mod guard;
pub mod propagate;
mod session_worktree;

pub(crate) use session_worktree::SessionWorktreeState;
pub use session_worktree::{
    SessionWorktree, SessionWorktreeHandle, SessionWorktreeHost, SessionWorktreeManager,
};
