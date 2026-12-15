//! `SessionWorktreeWorkspace` 的适配契约：建立映射、收尾结局映射与调用参数。
//!
//! 本文件经 `src/subagent/workspace.rs` 的 `#[cfg(test)]` + `#[path]` 入口挂进 lib 测试目标。
//! 上游的会话 worktree 服务用一件记录型替身代替：用例只核对适配器**怎么调**它、**怎么翻译**
//! 它的返回与错误，不碰真实 git。

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use agent_coordination_contracts::{SubagentWorkspacePort, WorkspaceRelease};
use context_management_contracts::session::service::SessionWorktreeService;
use context_management_contracts::session::session_worktree::{
    PersistedWorktreeSession, SessionWorktreeApi, WorktreeError, WorktreeExitAction,
    WorktreeExitResponse, WorktreeSession,
};
use context_management_contracts::{BoxFuture, SessionId};

use super::SessionWorktreeWorkspace;

/// 一次 `exit_worktree` 调用的入参。
#[derive(Clone, Debug, Eq, PartialEq)]
struct ExitCall {
    /// 目标会话。
    session_id: SessionId,
    /// 退出动作（适配器固定 `Remove`）。
    action: WorktreeExitAction,
    /// 是否允许丢弃变更（适配器固定 `false`：有变更时保留）。
    discard_changes: bool,
}

/// 会话 worktree 服务的记录型替身。
#[derive(Clone, Default)]
struct FakeWorktreeService {
    /// 共享状态。
    state: Arc<Mutex<FakeState>>,
}

/// 替身的共享状态。
#[derive(Default)]
struct FakeState {
    /// 每次 `create_worktree_session` 的入参（会话、名称）。
    creates: Vec<(SessionId, Option<String>)>,
    /// 每次 `exit_worktree` 的入参。
    exits: Vec<ExitCall>,
    /// `create` 的返回值脚本。
    create_result: Option<Result<WorktreeSession, WorktreeError>>,
    /// `exit` 的返回值脚本。
    exit_result: Option<Result<WorktreeExitResponse, WorktreeError>>,
}

impl FakeWorktreeService {
    /// 构造一件默认返回可用结果的替身。
    fn new() -> Self {
        Self::default()
    }

    /// 脚本化 `create_worktree_session` 的返回值。
    fn script_create(&self, result: Result<WorktreeSession, WorktreeError>) {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .create_result = Some(result);
    }

    /// 脚本化 `exit_worktree` 的返回值。
    fn script_exit(&self, result: Result<WorktreeExitResponse, WorktreeError>) {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .exit_result = Some(result);
    }

    /// 已记录的建立入参。
    fn creates(&self) -> Vec<(SessionId, Option<String>)> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .creates
            .clone()
    }

    /// 已记录的退出入参。
    fn exits(&self) -> Vec<ExitCall> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .exits
            .clone()
    }
}

impl SessionWorktreeApi for FakeWorktreeService {
    /// 记录入参并按脚本返回。
    fn create_worktree_session<'a>(
        &'a self,
        session_id: &'a SessionId,
        name: Option<String>,
    ) -> BoxFuture<'a, Result<WorktreeSession, WorktreeError>> {
        Box::pin(async move {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state.creates.push((session_id.clone(), name));
            state
                .create_result
                .take()
                .unwrap_or_else(|| Err(WorktreeError::Git("no scripted result".to_owned())))
        })
    }

    /// 记录入参并按脚本返回。
    fn exit_worktree<'a>(
        &'a self,
        session_id: &'a SessionId,
        action: WorktreeExitAction,
        discard_changes: bool,
    ) -> BoxFuture<'a, Result<WorktreeExitResponse, WorktreeError>> {
        Box::pin(async move {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state.exits.push(ExitCall {
                session_id: session_id.clone(),
                action,
                discard_changes,
            });
            state
                .exit_result
                .take()
                .unwrap_or_else(|| Err(WorktreeError::Git("no scripted result".to_owned())))
        })
    }

    /// 不在本适配器的调用路径上：桩实现只在用例误调时暴露。
    fn cleanup_stale_worktrees(&self) -> BoxFuture<'_, Result<(), WorktreeError>> {
        Box::pin(async move { Ok(()) })
    }

    /// 不在本适配器的调用路径上：固定回答“不是 PR 引用”。
    fn parse_pr_reference(&self, _input: &str) -> Result<Option<u32>, WorktreeError> {
        Ok(None)
    }
}

/// 构造一次带给定路径与分支的 worktree 会话记录。
fn worktree_session(session_id: &SessionId, path: &str, branch: &str) -> WorktreeSession {
    WorktreeSession {
        persisted: PersistedWorktreeSession {
            original_cwd: PathBuf::from("/repo"),
            worktree_path: PathBuf::from(path),
            worktree_name: branch.to_owned(),
            worktree_branch: branch.to_owned(),
            original_branch: "main".to_owned(),
            original_head_commit: "deadbeef".to_owned(),
            session_id: session_id.clone(),
            tmux_session_name: None,
            hook_based: false,
        },
        creation_duration_ms: Some(3),
        used_sparse_paths: Some(false),
    }
}

/// 构造一次成功退出的响应。
fn exit_response(action: WorktreeExitAction) -> WorktreeExitResponse {
    WorktreeExitResponse {
        action,
        original_cwd: PathBuf::from("/repo"),
        worktree_path: PathBuf::from("/worktrees/agent-1"),
        worktree_branch: Some("agent/agent-1".to_owned()),
        tmux_session_name: None,
        discarded_files: None,
        discarded_commits: None,
        message: "exited".to_owned(),
    }
}

/// 用替身装出真实服务形状。
fn service(fake: FakeWorktreeService) -> Arc<SessionWorktreeService> {
    Arc::new(SessionWorktreeService {
        api: Box::new(fake),
    })
}

#[tokio::test]
async fn create_returns_the_persisted_path_and_branch() {
    let fake = FakeWorktreeService::new();
    let session_id = SessionId::from("agent-1");
    fake.script_create(Ok(worktree_session(
        &session_id,
        "/worktrees/agent-1",
        "agent/agent-1",
    )));
    let workspace = SessionWorktreeWorkspace::new(service(fake.clone()));
    assert!(workspace.is_available());

    let lease = workspace
        .create(&session_id)
        .await
        .expect("the worktree service creates the copy");

    assert_eq!(lease.session_id, session_id);
    assert_eq!(lease.path, PathBuf::from("/worktrees/agent-1"));
    assert_eq!(lease.branch, "agent/agent-1");
    assert_eq!(
        fake.creates(),
        vec![(SessionId::from("agent-1"), None)],
        "the adapter asks the service to name the worktree itself"
    );
}

#[tokio::test]
async fn a_clean_release_maps_to_removed_and_discards_nothing() {
    let fake = FakeWorktreeService::new();
    let session_id = SessionId::from("agent-1");
    fake.script_exit(Ok(exit_response(WorktreeExitAction::Remove)));
    let workspace = SessionWorktreeWorkspace::new(service(fake.clone()));
    let lease = agent_coordination_contracts::WorkspaceLease {
        session_id: session_id.clone(),
        path: PathBuf::from("/worktrees/agent-1"),
        branch: "agent/agent-1".to_owned(),
    };

    let release = workspace
        .release(&lease)
        .await
        .expect("a clean worktree is removed");

    assert_eq!(release, WorkspaceRelease::Removed);
    assert_eq!(
        fake.exits(),
        vec![ExitCall {
            session_id,
            action: WorktreeExitAction::Remove,
            discard_changes: false,
        }],
        "the adapter removes the copy but never discards changes"
    );
}

#[tokio::test]
async fn a_dirty_release_maps_to_kept() {
    let fake = FakeWorktreeService::new();
    let session_id = SessionId::from("agent-1");
    fake.script_exit(Err(WorktreeError::WriteConflict {
        changed_files: 2,
        commits: 1,
        worktree_branch: "agent/agent-1".to_owned(),
    }));
    let workspace = SessionWorktreeWorkspace::new(service(fake.clone()));
    let lease = agent_coordination_contracts::WorkspaceLease {
        session_id: session_id.clone(),
        path: PathBuf::from("/worktrees/agent-1"),
        branch: "agent/agent-1".to_owned(),
    };

    let release = workspace
        .release(&lease)
        .await
        .expect("a dirty worktree is kept, which is a successful outcome");

    assert_eq!(release, WorkspaceRelease::Kept);
}

#[tokio::test]
async fn an_untracked_release_is_an_error_that_names_no_path() {
    let fake = FakeWorktreeService::new();
    let session_id = SessionId::from("agent-1");
    fake.script_exit(Err(WorktreeError::NoActiveWorktree));
    let workspace = SessionWorktreeWorkspace::new(service(fake));
    let lease = agent_coordination_contracts::WorkspaceLease {
        session_id: session_id.clone(),
        path: PathBuf::from("/worktrees/agent-1"),
        branch: "agent/agent-1".to_owned(),
    };

    let error = workspace
        .release(&lease)
        .await
        .expect_err("a copy the service no longer tracks cannot be claimed removed");

    let detail = match error {
        agent_coordination_contracts::AgentCoordinationError::Internal { detail } => detail,
        other => panic!("expected an internal error, got {other:?}"),
    };
    assert!(
        detail.contains("no_active_worktree"),
        "the detail keeps the stable classification: {detail}"
    );
    assert!(
        !detail.contains("/worktrees/agent-1"),
        "the detail never carries a local path: {detail}"
    );
}
