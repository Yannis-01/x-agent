//! session-worktree 的数据结构与错误类型。

use crate::SessionId;
use serde::{Deserialize, Serialize};
use std::{fmt, path::PathBuf};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PersistedWorktreeSession {
    pub original_cwd: PathBuf,
    pub worktree_path: PathBuf,
    pub worktree_name: String,
    pub worktree_branch: String,
    pub original_branch: String,
    pub original_head_commit: String,
    pub session_id: SessionId,
    pub tmux_session_name: Option<String>,
    pub hook_based: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorktreeSession {
    pub persisted: PersistedWorktreeSession,
    pub creation_duration_ms: Option<u64>,
    pub used_sparse_paths: Option<bool>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum WorktreeExitAction {
    Keep,
    Remove,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorktreeExitResponse {
    pub action: WorktreeExitAction,
    pub original_cwd: PathBuf,
    pub worktree_path: PathBuf,
    pub worktree_branch: Option<String>,
    pub tmux_session_name: Option<String>,
    pub discarded_files: Option<u32>,
    pub discarded_commits: Option<u32>,
    pub message: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WorktreeError {
    InvalidInput(String),
    Unauthorized,
    NoActiveWorktree,
    /// 会话不存在（从未创建、已被删除，或会话 ID 非法）。
    ///
    /// 与 [`Self::NoActiveWorktree`] 分开：前者是 404（会话都没有），后者是「会话存在但没有
    /// 工作树」（410）。合成一个变体会让客户端把「ID 写错了」当成「没有工作树」。
    SessionNotFound,
    WriteConflict {
        changed_files: u32,
        commits: u32,
        worktree_branch: String,
    },
    HookFailed(String),
    Git(String),
    Io(String),
}

impl fmt::Display for WorktreeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidInput(msg) => write!(f, "invalid worktree input: {msg}"),
            Self::Unauthorized => write!(f, "unauthorized worktree access"),
            Self::NoActiveWorktree => write!(f, "no active worktree in session"),
            Self::SessionNotFound => write!(f, "session not found"),
            Self::WriteConflict {
                changed_files,
                commits,
                worktree_branch,
            } => write!(
                f,
                "worktree '{worktree_branch}' has {changed_files} uncommitted file(s) and {commits} unpushed commit(s)"
            ),
            Self::HookFailed(msg) => write!(f, "worktree hook failed: {msg}"),
            Self::Git(msg) => write!(f, "git worktree error: {msg}"),
            Self::Io(msg) => write!(f, "worktree io error: {msg}"),
        }
    }
}

impl std::error::Error for WorktreeError {}

/// `session-management/session/worktree_enter` 事件的载荷：会话已进入（或崩溃恢复重新激活）隔离 Worktree。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionWorktreeEnterPayload {
    /// 激活的 Worktree 会话事实（含 `session_id`、`worktree_path`、`original_cwd`、分支等）。
    pub worktree: PersistedWorktreeSession,
    /// `true` 表示会话恢复（`session-management/session/state-restored`）重新激活；`false` 表示新创建进入。
    pub restored: bool,
}

/// `session-management/session/worktree_exit` 事件的业务属性：会话已退出隔离 Worktree 并切回原工作目录；会话归属在外层。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionWorktreeExitPayload {
    /// 退出动作（`Keep` 保留目录 / `Remove` 删除目录与分支）。
    pub action: WorktreeExitAction,
    /// 切回的原始工作目录。
    pub original_cwd: PathBuf,
    /// 退出的 Worktree 路径。
    pub worktree_path: PathBuf,
    /// 退出的 Worktree 分支名。
    pub worktree_branch: Option<String>,
}
