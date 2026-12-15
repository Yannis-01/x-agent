//! `session-meta-gitbranch` 的单元测试：探测结果落成元数据值、值没变化时不重复落盘、探测不到时
//! 保持元数据不动。
//!
//! 会话元数据用可注入替身（`tests/support/session_meta_cwd.rs`），git 用在文件内定义的
//! `GitProvider` 替身：本组件只用到 `resolve_repo`，替身也只实现它。

#[path = "../../../support/session_meta_cwd.rs"]
mod doubles;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use context_management_contracts::context::context_token_meter::PermissionMode;
use context_management_contracts::session::service::SessionMetaService;
use context_management_contracts::session::session_meta::MetaValue;
use context_management_contracts::session::session_meta_gitbranch::{
    GIT_BRANCH, GIT_BRANCH_PLUGIN_NAME,
};
use core_contracts::SessionId;
use git_contracts::model::{
    CreateWorktreeRequest, CreatedWorktree, GitError, GitStatusSnapshot, GitWatchGuard,
    RemoveWorktreeOutcome, RemoveWorktreeRequest, RepoInfo, WorktreeDirtyCheck, WorktreeInfo,
};
use git_contracts::services::{GitFuture, GitProvider, GitService};
use git_contracts::{GitDiffRequest, GitDiffResult};

use super::{SessionMetaGitBranch, branch_value};
use codeagent_plugin_session_management::codeagent::transcript::PendingInits;
use doubles::{CwdFakeLifecycle, CwdFakeMeta};

/// 探测替身的回答。
enum Answer {
    /// 探测成功，当前分支为给定值（`None` 表示不是仓库或游离 HEAD）。
    Branch(Option<&'static str>),
    /// 探测本身失败。
    Failing,
}

/// `resolve_repo` 的替身：按 [`Answer`] 回答，并记录调用次数。
struct FakeGit {
    calls: AtomicUsize,
    answer: Answer,
}

impl FakeGit {
    fn new(answer: Answer) -> Self {
        Self {
            calls: AtomicUsize::new(0),
            answer,
        }
    }

    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

impl GitProvider for FakeGit {
    fn get_working_tree_diff<'a>(
        &'a self,
        _request: GitDiffRequest,
    ) -> GitFuture<'a, GitDiffResult> {
        unused()
    }

    fn resolve_repo<'a>(&'a self, _cwd: &'a Path) -> GitFuture<'a, Option<RepoInfo>> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let answer = match &self.answer {
            Answer::Branch(branch) => Ok(Some(repo(branch.map(str::to_owned)))),
            Answer::Failing => Err(GitError::Io("injected resolve failure".to_owned())),
        };
        Box::pin(async move { answer })
    }

    fn get_status<'a>(
        &'a self,
        _cwd: &'a Path,
        _porcelain: bool,
    ) -> GitFuture<'a, Option<GitStatusSnapshot>> {
        unused()
    }

    fn list_worktrees<'a>(&'a self, _repo_root: &'a Path) -> GitFuture<'a, Vec<WorktreeInfo>> {
        unused()
    }

    fn create_worktree<'a>(
        &'a self,
        _req: CreateWorktreeRequest,
    ) -> GitFuture<'a, CreatedWorktree> {
        unused()
    }

    fn remove_worktree<'a>(
        &'a self,
        _req: RemoveWorktreeRequest,
    ) -> GitFuture<'a, RemoveWorktreeOutcome> {
        unused()
    }

    fn inspect_worktree<'a>(
        &'a self,
        _repo_root: &'a Path,
        _worktree_path: &'a Path,
        _base_ref: Option<&'a str>,
    ) -> GitFuture<'a, WorktreeDirtyCheck> {
        unused()
    }

    fn watch_git_head<'a>(
        &'a self,
        _dir: &'a Path,
        _tx: tokio::sync::mpsc::UnboundedSender<git_contracts::model::GitHeadChanged>,
    ) -> GitFuture<'a, GitWatchGuard> {
        unused()
    }

    fn parse_pr_reference(&self, _input: &str) -> Result<Option<u32>, GitError> {
        unimplemented!("本组件的路径不会解析 PR 引用")
    }
}

/// 测试路径上不可达的方法统一返回 `Io`：被调到即是缺陷。
fn unused<'a, T: Send + 'a>() -> GitFuture<'a, T> {
    Box::pin(async { Err(GitError::Io("unused git method".to_owned())) })
}

fn repo(branch: Option<String>) -> RepoInfo {
    RepoInfo {
        repo_root: PathBuf::from("/repo"),
        git_dir: PathBuf::from("/repo/.git"),
        common_dir: PathBuf::from("/repo/.git"),
        current_root: PathBuf::from("/repo"),
        current_branch: branch,
        head_commit: None,
        default_branch: Some("main".to_owned()),
        remote_url: None,
        is_linked_worktree: false,
    }
}

fn service(fake: &Arc<CwdFakeMeta>) -> Arc<SessionMetaService> {
    Arc::new(SessionMetaService {
        lifecycle: Box::new(CwdFakeLifecycle::default()),
        api: Box::new((**fake).clone()),
    })
}

fn session() -> SessionId {
    SessionId::from("0f1e2d3c-4b5a-6978-8796-a5b4c3d2e1f0")
}

/// SDV for the metadata value of a probed branch.
/// # Brief
/// A probed branch name is written as a string under the plugin's key, and a directory that is not
/// a repository is written as `null` — the contract's `gitBranch` distinguishes "checked, no branch"
/// from "never checked".
#[tokio::test]
async fn refresh_writes_the_branch_or_null() {
    let fake = Arc::new(CwdFakeMeta::new());
    let git = Arc::new(GitService::new(FakeGit::new(Answer::Branch(Some(
        "feature/x",
    )))));
    let branch = SessionMetaGitBranch::new(
        service(&fake),
        Some(Arc::clone(&git)),
        PendingInits::default(),
    );
    branch.refresh(&session(), Path::new("/repo")).await;
    assert_eq!(
        fake.value(GIT_BRANCH_PLUGIN_NAME, GIT_BRANCH),
        Some(serde_json::json!("feature/x"))
    );
    assert_eq!(fake.writes().len(), 1);

    let detached = Arc::new(CwdFakeMeta::new());
    let git = Arc::new(GitService::new(FakeGit::new(Answer::Branch(None))));
    let branch = SessionMetaGitBranch::new(service(&detached), Some(git), PendingInits::default());
    branch.refresh(&session(), Path::new("/not-a-repo")).await;
    assert_eq!(
        detached.value(GIT_BRANCH_PLUGIN_NAME, GIT_BRANCH),
        Some(MetaValue::Null)
    );
}

/// SDV for an unchanged branch.
/// # Brief
/// Writing the same branch twice appends only one metadata fact: every extra turn or directory
/// event must not grow the transcript with a redundant `MetadataChanged`.
#[tokio::test]
async fn refresh_skips_a_branch_that_did_not_change() {
    let fake = Arc::new(CwdFakeMeta::new());
    let git = Arc::new(GitService::new(FakeGit::new(Answer::Branch(Some("main")))));
    let branch = SessionMetaGitBranch::new(service(&fake), Some(git), PendingInits::default());
    branch.refresh(&session(), Path::new("/repo")).await;
    branch.refresh(&session(), Path::new("/repo")).await;
    assert_eq!(fake.writes().len(), 1);
}

/// SDV for an undecidable branch.
/// # Brief
/// A failing probe and an absent git service both leave the metadata untouched: writing `null` there
/// would claim "no branch" when the branch is merely unknown.
#[tokio::test]
async fn refresh_leaves_the_value_when_the_branch_is_unknown() {
    let failing = Arc::new(CwdFakeMeta::new());
    let git = Arc::new(GitService::new(FakeGit::new(Answer::Failing)));
    let branch = SessionMetaGitBranch::new(service(&failing), Some(git), PendingInits::default());
    branch.refresh(&session(), Path::new("/repo")).await;
    assert!(failing.writes().is_empty());
    assert_eq!(failing.value(GIT_BRANCH_PLUGIN_NAME, GIT_BRANCH), None);

    let absent = Arc::new(CwdFakeMeta::new());
    let branch = SessionMetaGitBranch::new(service(&absent), None, PendingInits::default());
    branch.refresh(&session(), Path::new("/repo")).await;
    assert!(absent.writes().is_empty());
}

/// SDV for a branch that is already known.
/// # Brief
/// Entering an isolated worktree records the branch from the worktree record without running git.
#[tokio::test]
async fn record_writes_a_known_branch_without_probing() {
    let fake = Arc::new(CwdFakeMeta::new());
    let provider = Arc::new(FakeGit::new(Answer::Failing));
    let shared: Arc<dyn GitProvider> = provider.clone();
    let git = Arc::new(GitService::from_shared(shared));
    let branch = SessionMetaGitBranch::new(service(&fake), Some(git), PendingInits::default());
    branch.record(&session(), Some("wt/agent-1")).await;
    assert_eq!(
        fake.value(GIT_BRANCH_PLUGIN_NAME, GIT_BRANCH),
        Some(serde_json::json!("wt/agent-1"))
    );
    // 已知分支时不再探测：替身按 `Failing` 回答，真被调用过会留下调用记录。
    assert_eq!(provider.calls(), 0);
}

/// SDV for the metadata encoding.
/// # Brief
/// The value written for a branch is a plain JSON string, and the absence of a branch is `null`.
#[test]
fn branch_value_encodes_a_missing_branch_as_null() {
    assert_eq!(branch_value(Some("main")), serde_json::json!("main"));
    assert_eq!(branch_value(None), MetaValue::Null);
}

/// 待落盘会话的记账写入先跳过（不探测也不落盘），会话落盘后由第一条消息补写。
#[tokio::test]
async fn a_pending_session_defers_the_branch_until_it_is_materialized() {
    let fake = Arc::new(CwdFakeMeta::new());
    let provider = Arc::new(FakeGit::new(Answer::Branch(Some("feature/x"))));
    let shared: Arc<dyn GitProvider> = provider.clone();
    let pending = PendingInits::default();
    let id = session();
    pending.defer(
        &id,
        PathBuf::from("/repo"),
        None,
        crate::codeagent::session::codec::init_entry(
            &id,
            Path::new("/repo"),
            PermissionMode::Default,
            None,
            None,
            None,
            "2026-12-01T00:00:00.000Z",
        ),
    );
    let branch = SessionMetaGitBranch::new(
        service(&fake),
        Some(Arc::new(GitService::from_shared(shared))),
        pending.clone(),
    );

    // 待落盘：创建钩子与 `cd` 都不写，连 git 都不探测。
    branch.refresh(&id, Path::new("/repo")).await;
    branch.record(&id, Some("wt/agent-1")).await;
    assert!(fake.writes().is_empty());
    assert_eq!(provider.calls(), 0);

    // 落盘后补写一次；已有值之后再补写都不再探测、不再追加。
    pending.forget(&id);
    branch.refresh_if_absent(&id, Path::new("/repo")).await;
    assert_eq!(
        fake.value(GIT_BRANCH_PLUGIN_NAME, GIT_BRANCH),
        Some(serde_json::json!("feature/x"))
    );
    assert_eq!(provider.calls(), 1);
    branch.refresh_if_absent(&id, Path::new("/repo")).await;
    assert_eq!(provider.calls(), 1);
    assert_eq!(fake.writes().len(), 1);
}
