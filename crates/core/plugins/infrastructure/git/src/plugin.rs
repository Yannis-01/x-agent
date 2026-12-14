//! Lifecycle and service adapter for the `git` infrastructure plugin.

mod factory;

pub use factory::{Activation, Factory};

use crate::{diff, exec::GitExec, repo::RepoResolver, watcher, worktree};
use cordis_plugin_sdk::{GenerationCancellation, Plugin, PluginRunContext, Service};
use git_contracts::{
    CreateWorktreeRequest, CreatedWorktree, GitDiffRequest, GitDiffResult, GitError, GitFuture,
    GitHeadChanged, GitProvider, GitService, GitStatusSnapshot, GitWatchGuard,
    RemoveWorktreeOutcome, RemoveWorktreeRequest, RepoInfo, WorktreeDirtyCheck, WorktreeInfo,
};
use std::{
    convert::Infallible,
    io,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use tokio::sync::mpsc;

#[derive(Clone, Debug)]
pub struct GitPluginConfig {
    pub git_binary: Option<PathBuf>,
    pub status_ttl: Duration,
    pub porcelain_ttl: Duration,
    pub lock_budget: Duration,
}

impl Default for GitPluginConfig {
    fn default() -> Self {
        Self {
            git_binary: None,
            status_ttl: Duration::from_secs(10),
            porcelain_ttl: Duration::from_secs(5),
            lock_budget: Duration::from_secs(60),
        }
    }
}

pub struct GitPlugin;

impl Plugin for GitPlugin {
    type Config = GitPluginConfig;
    type Input = GitPluginConfig;
    type PrepareError = io::Error;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        GitService::NAME
    }

    fn prepare(&self, config: Self::Config) -> Result<Self::Input, io::Error> {
        Ok(config)
    }

    async fn apply(&self, ctx: PluginRunContext, config: &Self::Input) -> Result<(), io::Error> {
        let retired = Arc::new(AtomicBool::new(false));
        let retire_flag = Arc::clone(&retired);
        ctx.defer("retire git infrastructure service", move || async move {
            retire_flag.store(true, Ordering::Release);
            Ok::<_, Infallible>(())
        })
        .map_err(io::Error::other)?;

        let exec = Arc::new(GitExec::new(config.git_binary.clone()));
        let resolver = Arc::new(RepoResolver::new(
            Arc::clone(&exec),
            config.status_ttl,
            config.porcelain_ttl,
        ));
        let provider = ManagedGitProvider {
            exec,
            resolver,
            retired,
            generation: ctx.cancellation(),
            lock_budget: config.lock_budget,
        };
        ctx.provide(Arc::new(GitService::new(provider)))
            .map_err(io::Error::other)?;
        Ok(())
    }
}

struct ManagedGitProvider {
    exec: Arc<GitExec>,
    resolver: Arc<RepoResolver>,
    retired: Arc<AtomicBool>,
    generation: GenerationCancellation,
    lock_budget: Duration,
}

impl ManagedGitProvider {
    fn check_active(&self) -> Result<(), GitError> {
        if self.retired.load(Ordering::Acquire) || self.generation.is_cancelled() {
            return Err(GitError::Retired);
        }
        Ok(())
    }
}

impl GitProvider for ManagedGitProvider {
    fn get_working_tree_diff<'a>(
        &'a self,
        request: GitDiffRequest,
    ) -> GitFuture<'a, GitDiffResult> {
        Box::pin(async move {
            self.check_active()?;
            diff::get_working_tree_diff(&self.exec, &self.resolver, request).await
        })
    }

    fn resolve_repo<'a>(&'a self, cwd: &'a Path) -> GitFuture<'a, Option<RepoInfo>> {
        Box::pin(async move {
            self.check_active()?;
            self.resolver.resolve_repo(cwd).await
        })
    }

    fn get_status<'a>(
        &'a self,
        cwd: &'a Path,
        porcelain: bool,
    ) -> GitFuture<'a, Option<GitStatusSnapshot>> {
        Box::pin(async move {
            self.check_active()?;
            self.resolver.get_status(cwd, porcelain).await
        })
    }

    fn list_worktrees<'a>(&'a self, repo_root: &'a Path) -> GitFuture<'a, Vec<WorktreeInfo>> {
        Box::pin(async move {
            self.check_active()?;
            worktree::list_worktrees(&self.exec, &self.resolver, repo_root).await
        })
    }

    fn create_worktree<'a>(&'a self, req: CreateWorktreeRequest) -> GitFuture<'a, CreatedWorktree> {
        Box::pin(async move {
            self.check_active()?;
            worktree::create_worktree(&self.exec, &self.resolver, req, self.lock_budget).await
        })
    }

    fn remove_worktree<'a>(
        &'a self,
        req: RemoveWorktreeRequest,
    ) -> GitFuture<'a, RemoveWorktreeOutcome> {
        Box::pin(async move {
            self.check_active()?;
            worktree::remove_worktree(&self.exec, &self.resolver, req, self.lock_budget).await
        })
    }

    fn inspect_worktree<'a>(
        &'a self,
        repo_root: &'a Path,
        worktree_path: &'a Path,
        base_ref: Option<&'a str>,
    ) -> GitFuture<'a, WorktreeDirtyCheck> {
        Box::pin(async move {
            self.check_active()?;
            worktree::inspect_worktree(
                &self.exec,
                &self.resolver,
                repo_root,
                worktree_path,
                base_ref,
            )
            .await
        })
    }

    fn watch_git_head<'a>(
        &'a self,
        dir: &'a Path,
        tx: mpsc::UnboundedSender<GitHeadChanged>,
    ) -> GitFuture<'a, GitWatchGuard> {
        Box::pin(async move {
            self.check_active()?;
            watcher::watch_git_head(
                Arc::clone(&self.exec),
                Arc::clone(&self.resolver),
                dir.to_path_buf(),
                tx,
                Arc::clone(&self.retired),
            )
            .await
        })
    }

    fn parse_pr_reference(&self, input: &str) -> Result<Option<u32>, GitError> {
        self.check_active()?;
        Ok(worktree::parse_pr_reference(input))
    }
}
