//! session-worktree 的数据结构与错误类型。

use crate::SessionId;
use std::path::PathBuf;

#[derive(Clone, Debug)]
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

#[derive(Clone, Debug)]
pub struct WorktreeSession {
    pub persisted: PersistedWorktreeSession,
    pub creation_duration_ms: Option<u64>,
    pub used_sparse_paths: Option<bool>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WorktreeExitAction {
    Keep,
    Remove,
}

#[derive(Clone, Debug)]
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

#[derive(Clone, Debug)]
pub enum WorktreeError {
    InvalidInput(String),
    Unauthorized,
    NoActiveWorktree,
    WriteConflict {
        changed_files: u32,
        commits: u32,
        worktree_branch: String,
    },
    Git(String),
    Io(String),
}
