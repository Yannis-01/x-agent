use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use thiserror::Error;
use tokio::sync::oneshot;

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum GitError {
    #[error("git binary is unavailable")]
    GitUnavailable,
    #[error("directory is not inside a git repository")]
    NotARepository,
    #[error("invalid worktree slug: {0}")]
    InvalidSlug(String),
    #[error("unsafe worktree path: {0}")]
    UnsafePath(String),
    #[error(
        "worktree has {changed_files} uncommitted file(s) and {commits} commit(s) beyond the base"
    )]
    DirtyWorktree { changed_files: u32, commits: u32 },
    #[error("worktree state verification failed: {0}")]
    VerificationFailed(String),
    #[error("git command timed out")]
    CommandTimeout,
    #[error("working tree diff exceeds the resource limit")]
    DiffLimitExceeded,
    #[error("git command failed: {0}")]
    CommandFailed(String),
    #[error("worktree lock timed out")]
    LockTimeout,
    #[error("git io error: {0}")]
    Io(String),
    #[error("git service has retired")]
    Retired,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepoInfo {
    pub repo_root: PathBuf,
    pub git_dir: PathBuf,
    pub common_dir: PathBuf,
    pub current_root: PathBuf,
    pub current_branch: Option<String>,
    pub head_commit: Option<String>,
    pub default_branch: Option<String>,
    pub remote_url: Option<String>,
    pub is_linked_worktree: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitStatusSnapshot {
    pub branch: Option<String>,
    pub head_commit: Option<String>,
    pub dirty: bool,
    pub untracked_count: u32,
    pub staged_count: u32,
    pub modified_count: u32,
    pub ahead: u32,
    pub behind: u32,
    pub porcelain_lines: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorktreeInfo {
    pub path: PathBuf,
    pub head_commit: Option<String>,
    pub branch: Option<String>,
    pub is_main: bool,
    pub is_bare: bool,
    pub locked: bool,
    pub prunable: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CreateWorktreeRequest {
    pub repo_root: PathBuf,
    pub worktree_name: String,
    pub base_branch: Option<String>,
    pub sparse_paths: Vec<String>,
    pub retry_on_conflict: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreatedWorktree {
    pub repo_root: PathBuf,
    pub worktree_path: PathBuf,
    pub worktree_name: String,
    pub worktree_branch: String,
    pub original_branch: String,
    pub original_head_commit: String,
    /// 新工作树实际检出的起始提交。比较新增提交时使用该值，避免分支移动影响结果。
    pub base_commit: String,
    pub used_sparse_paths: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RemoveWorktreeMode {
    CleanOnly,
    Force,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RemoveWorktreeScope {
    Whitelist,
    ActiveEntry,
    JustCreated,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoveWorktreeRequest {
    pub repo_root: PathBuf,
    pub worktree_path: PathBuf,
    pub base_ref: Option<String>,
    pub mode: RemoveWorktreeMode,
    pub scope: RemoveWorktreeScope,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorktreeDirtyCheck {
    pub changed_files: u32,
    pub commits: u32,
    pub verifiable: bool,
}

impl WorktreeDirtyCheck {
    pub fn is_clean(&self) -> bool {
        self.verifiable && self.changed_files == 0 && self.commits == 0
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoveWorktreeOutcome {
    pub removed: bool,
    pub dirty_check: Option<WorktreeDirtyCheck>,
    pub branch_deleted: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitHeadChanged {
    pub watched_dir: PathBuf,
    pub branch: Option<String>,
    pub head_commit: Option<String>,
}

/// Drops the background HEAD watcher when released.
#[derive(Debug)]
pub struct GitWatchGuard {
    _stop_tx: Option<oneshot::Sender<()>>,
}

impl GitWatchGuard {
    pub fn new(stop_tx: oneshot::Sender<()>) -> Self {
        Self {
            _stop_tx: Some(stop_tx),
        }
    }

    pub fn noop() -> Self {
        Self { _stop_tx: None }
    }
}
