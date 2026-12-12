//! 会话级 Git Worktree 编排模块（消费 `git-contracts`，进退/恢复时同步更新 `SessionService::change_cwd`
//! 与 `SessionMetaService`，并广播 `session/cwd_change`、`session/worktree_enter`、`session/worktree_exit`）。

pub mod config;
pub mod guard;
pub mod propagate;
mod session_worktree;

pub(crate) use session_worktree::SessionWorktreeState;
pub use session_worktree::{
    SessionWorktree, SessionWorktreeHandle, SessionWorktreeHost, SessionWorktreeManager,
};
