use crate::model::{
    CreateWorktreeRequest, CreatedWorktree, GitError, GitHeadChanged, GitStatusSnapshot,
    GitWatchGuard, RemoveWorktreeOutcome, RemoveWorktreeRequest, RepoInfo, WorktreeDirtyCheck,
    WorktreeInfo,
};
use crate::{GitDiffRequest, GitDiffResult};
use std::{future::Future, path::Path, pin::Pin, sync::Arc};
use tokio::sync::mpsc;

pub type GitFuture<'a, T> = Pin<Box<dyn Future<Output = Result<T, GitError>> + Send + 'a>>;

pub trait GitProvider: Send + Sync {
    /// Read the net changes in the checkout containing the requested directory.
    fn get_working_tree_diff<'a>(&'a self, request: GitDiffRequest)
    -> GitFuture<'a, GitDiffResult>;

    fn resolve_repo<'a>(&'a self, cwd: &'a Path) -> GitFuture<'a, Option<RepoInfo>>;

    fn get_status<'a>(
        &'a self,
        cwd: &'a Path,
        porcelain: bool,
    ) -> GitFuture<'a, Option<GitStatusSnapshot>>;

    fn list_worktrees<'a>(&'a self, repo_root: &'a Path) -> GitFuture<'a, Vec<WorktreeInfo>>;

    fn create_worktree<'a>(&'a self, req: CreateWorktreeRequest) -> GitFuture<'a, CreatedWorktree>;

    fn remove_worktree<'a>(
        &'a self,
        req: RemoveWorktreeRequest,
    ) -> GitFuture<'a, RemoveWorktreeOutcome>;

    fn inspect_worktree<'a>(
        &'a self,
        repo_root: &'a Path,
        worktree_path: &'a Path,
        base_ref: Option<&'a str>,
    ) -> GitFuture<'a, WorktreeDirtyCheck>;

    fn watch_git_head<'a>(
        &'a self,
        dir: &'a Path,
        tx: mpsc::UnboundedSender<GitHeadChanged>,
    ) -> GitFuture<'a, GitWatchGuard>;

    fn parse_pr_reference(&self, input: &str) -> Result<Option<u32>, GitError>;
}

#[derive(Clone)]
pub struct GitService(Arc<dyn GitProvider>);

impl GitService {
    pub fn new(backend: impl GitProvider + 'static) -> Self {
        Self(Arc::new(backend))
    }

    pub fn from_shared(backend: Arc<dyn GitProvider>) -> Self {
        Self(backend)
    }
}

impl cordis_rs::Service for GitService {
    const NAME: &'static str = "codeagent.git";
}

impl GitProvider for GitService {
    fn get_working_tree_diff<'a>(
        &'a self,
        request: GitDiffRequest,
    ) -> GitFuture<'a, GitDiffResult> {
        self.0.get_working_tree_diff(request)
    }

    fn resolve_repo<'a>(&'a self, cwd: &'a Path) -> GitFuture<'a, Option<RepoInfo>> {
        self.0.resolve_repo(cwd)
    }

    fn get_status<'a>(
        &'a self,
        cwd: &'a Path,
        porcelain: bool,
    ) -> GitFuture<'a, Option<GitStatusSnapshot>> {
        self.0.get_status(cwd, porcelain)
    }

    fn list_worktrees<'a>(&'a self, repo_root: &'a Path) -> GitFuture<'a, Vec<WorktreeInfo>> {
        self.0.list_worktrees(repo_root)
    }

    fn create_worktree<'a>(&'a self, req: CreateWorktreeRequest) -> GitFuture<'a, CreatedWorktree> {
        self.0.create_worktree(req)
    }

    fn remove_worktree<'a>(
        &'a self,
        req: RemoveWorktreeRequest,
    ) -> GitFuture<'a, RemoveWorktreeOutcome> {
        self.0.remove_worktree(req)
    }

    fn inspect_worktree<'a>(
        &'a self,
        repo_root: &'a Path,
        worktree_path: &'a Path,
        base_ref: Option<&'a str>,
    ) -> GitFuture<'a, WorktreeDirtyCheck> {
        self.0.inspect_worktree(repo_root, worktree_path, base_ref)
    }

    fn watch_git_head<'a>(
        &'a self,
        dir: &'a Path,
        tx: mpsc::UnboundedSender<GitHeadChanged>,
    ) -> GitFuture<'a, GitWatchGuard> {
        self.0.watch_git_head(dir, tx)
    }

    fn parse_pr_reference(&self, input: &str) -> Result<Option<u32>, GitError> {
        self.0.parse_pr_reference(input)
    }
}
