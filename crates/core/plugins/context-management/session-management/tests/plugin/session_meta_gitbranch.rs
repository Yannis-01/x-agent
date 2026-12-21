//! `session-meta-gitbranch` 与 `cd` / Worktree 的真实插件栈回归：分支元数据在动作返回前同步刷新。
//!
//! 挂载真实的转录、会话元数据、会话、git、`session-meta-cwd`、`session-meta-gitbranch` 与
//! `session-worktree`，断言：
//! - `cd` 返回时分支元数据已是新目录的分支，返回的会话对象也带该分支；
//! - 进入/退出 Worktree 返回时分支元数据已切换到 Worktree 分支/退出目录分支；
//! - 事件订阅的异步刷新不会把最终结果回写成旧分支。

use std::path::Path;
use std::process::Command;
use std::time::Duration;

use super::support;
use codeagent_plugin_git::{GitPlugin, GitPluginConfig};
use codeagent_plugin_session_management::codeagent::session_worktree::SessionWorktree;
use codeagent_plugin_session_management::plugin::codeagent::session_meta_cwd::SessionMetaCwdPlugin;
use codeagent_plugin_session_management::plugin::codeagent::session_meta_gitbranch::SessionMetaGitBranchPlugin;
use context_management_contracts::session::service::{
    SessionMetaCwdService, SessionMetaService, SessionService, SessionWorktreeService,
};
use context_management_contracts::session::session::CreateSessionParams;
use context_management_contracts::session::session_meta::MetaValue;
use context_management_contracts::session::session_meta_gitbranch::{
    GIT_BRANCH, GIT_BRANCH_PLUGIN_NAME,
};
use context_management_contracts::session::session_worktree::WorktreeExitAction;
use context_management_contracts::transcript::transcript::{ReadParams, TranscriptTarget};
use cordis_plugin_sdk::PreparedPlugin;
use core_contracts::SessionId;

const SESSION: &str = "66666666-6666-4666-8666-666666666666";

fn git(repo: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .current_dir(repo)
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("LC_ALL", "C")
        .output()
        .expect("run git");
    assert!(
        out.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

fn init_repo(path: &Path, branch: &str) {
    std::fs::create_dir_all(path).unwrap();
    git(path, &["init", "-b", branch]);
    git(path, &["config", "user.email", "test@example.com"]);
    git(path, &["config", "user.name", "Test User"]);
    std::fs::write(path.join("README.md"), format!("{branch}\n")).unwrap();
    git(path, &["add", "."]);
    git(path, &["commit", "-m", "init"]);
}

async fn stored_branch(meta: &SessionMetaService, id: &SessionId) -> Option<String> {
    match meta
        .api
        .get_session_meta(id, GIT_BRANCH_PLUGIN_NAME, GIT_BRANCH)
        .await
        .unwrap()
    {
        Some(MetaValue::String(branch)) => Some(branch),
        _ => None,
    }
}

async fn wait_branch(meta: &SessionMetaService, id: &SessionId, expected: &str) -> String {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let Some(branch) = stored_branch(meta, id).await
                && branch == expected
            {
                return branch;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("git branch metadata never became {expected}"))
}

#[tokio::test]
async fn cd_and_worktree_refresh_git_branch_before_returning() {
    let home = tempfile::tempdir().unwrap();
    let repo_a = home.path().join("repo-a");
    let repo_b = home.path().join("repo-b");
    init_repo(&repo_a, "branch-a");
    init_repo(&repo_b, "branch-b");

    let mut stack = support::mount::mount_stack(home.path(), None, None).await;
    let root = stack.runtime.context();
    stack.fibers.push(
        root.plugin(GitPlugin, GitPluginConfig::default())
            .await
            .unwrap(),
    );
    stack.fibers.push(
        root.spawn(PreparedPlugin::prepare(SessionMetaCwdPlugin, ()).unwrap())
            .await
            .unwrap(),
    );
    stack.fibers.push(
        root.spawn(PreparedPlugin::prepare(SessionMetaGitBranchPlugin, ()).unwrap())
            .await
            .unwrap(),
    );
    stack
        .fibers
        .push(root.plugin(SessionWorktree, ()).await.unwrap());
    let sessions = stack.service::<SessionService>();
    let meta = stack.service::<SessionMetaService>();
    let cwd = stack.service::<SessionMetaCwdService>();
    let worktrees = stack.service::<SessionWorktreeService>();

    let id = SessionId::from(SESSION);
    sessions
        .api
        .create_session(CreateSessionParams {
            session_id: Some(id.clone()),
            cwd: Some(repo_a),
            ..Default::default()
        })
        .await
        .unwrap();
    sessions
        .api
        .append_message(&id, support::user_message("m1", "hello"), None)
        .await
        .unwrap();
    wait_branch(&meta, &id, "branch-a").await;

    let change = cwd.api.set_cwd(&id, repo_b, Some(true)).await.unwrap();
    assert_eq!(stored_branch(&meta, &id).await.as_deref(), Some("branch-b"));
    assert_eq!(
        change.session.metadata.get(GIT_BRANCH),
        Some(&serde_json::json!("branch-b"))
    );

    let entered = worktrees
        .api
        .create_worktree_session(&id, Some("branch-wt".into()))
        .await
        .unwrap();
    let worktree_branch = entered.persisted.worktree_branch.clone();
    assert_eq!(
        stored_branch(&meta, &id).await.as_deref(),
        Some(worktree_branch.as_str())
    );

    worktrees
        .api
        .exit_worktree(&id, WorktreeExitAction::Keep, false)
        .await
        .unwrap();
    assert_eq!(stored_branch(&meta, &id).await.as_deref(), Some("branch-b"));
    // 给异步事件订阅的刷新留出执行机会，确认不会回写为旧分支。
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(stored_branch(&meta, &id).await.as_deref(), Some("branch-b"));
}

#[tokio::test]
async fn pending_session_gets_branch_on_get_and_persists_when_materialized() {
    let home = tempfile::tempdir().unwrap();
    let repo = home.path().join("repo");
    init_repo(&repo, "branch-a");

    let mut stack = support::mount::mount_stack(home.path(), None, None).await;
    let root = stack.runtime.context();
    stack.fibers.push(
        root.plugin(GitPlugin, GitPluginConfig::default())
            .await
            .unwrap(),
    );
    stack.fibers.push(
        root.spawn(PreparedPlugin::prepare(SessionMetaGitBranchPlugin, ()).unwrap())
            .await
            .unwrap(),
    );
    let sessions = stack.service::<SessionService>();
    let meta = stack.service::<SessionMetaService>();
    let transcript =
        stack.service::<context_management_contracts::transcript::service::TranscriptService>();
    let id = SessionId::from(SESSION);
    sessions
        .api
        .create_session(CreateSessionParams {
            session_id: Some(id.clone()),
            cwd: Some(repo.clone()),
            ..Default::default()
        })
        .await
        .unwrap();

    let response = sessions.api.get_session(&id).await.unwrap();
    assert_eq!(
        response.metadata.get(GIT_BRANCH),
        Some(&serde_json::json!("branch-a")),
        "待落盘会话的元数据从内存 transcript 视图读取"
    );
    let params = ReadParams::default();
    let target = TranscriptTarget::Session(id.clone());
    let planned = transcript
        .api
        .get_transcript_path(&id)
        .await
        .unwrap()
        .expect("pending session has a planned transcript path");
    assert!(!planned.exists(), "待落盘会话不应创建转录文件");
    let records = transcript.api.read_events(&target, &params).await.unwrap();
    assert!(
        records.iter().any(|record| {
            record.entry.get("name").and_then(serde_json::Value::as_str) == Some(GIT_BRANCH)
        }),
        "内存 transcript 视图应包含分支元数据"
    );

    // 第一条消息让会话物化，session-meta 把缓存的分支事实补写进转录。
    sessions
        .api
        .append_message(&id, support::user_message("m1", "hello"), None)
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let records = transcript.api.read_events(&target, &params).await.unwrap();
            if records.iter().any(|record| {
                record.entry.get("name").and_then(serde_json::Value::as_str) == Some(GIT_BRANCH)
            }) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("git_branch metadata should be flushed to transcript");
    wait_branch(&meta, &id, "branch-a").await;
}

#[tokio::test]
async fn metadata_before_first_user_message_stays_in_memory_until_prompt() {
    let home = tempfile::tempdir().unwrap();
    let repo = home.path().join("repo");
    init_repo(&repo, "branch-a");

    let mut stack = support::mount::mount_stack(home.path(), None, None).await;
    let root = stack.runtime.context();
    stack.fibers.push(
        root.plugin(GitPlugin, GitPluginConfig::default())
            .await
            .unwrap(),
    );
    stack.fibers.push(
        root.spawn(PreparedPlugin::prepare(SessionMetaGitBranchPlugin, ()).unwrap())
            .await
            .unwrap(),
    );
    let sessions = stack.service::<SessionService>();
    let meta = stack.service::<SessionMetaService>();
    let transcript =
        stack.service::<context_management_contracts::transcript::service::TranscriptService>();
    let id = SessionId::from(SESSION);
    sessions
        .api
        .create_session(CreateSessionParams {
            session_id: Some(id.clone()),
            cwd: Some(repo),
            ..Default::default()
        })
        .await
        .unwrap();

    meta.api
        .set_session_meta(
            context_management_contracts::session::session_meta::SetSessionMetaParams {
                session_id: id.clone(),
                plugin_name: "test".to_owned(),
                name: "note".to_owned(),
                value: serde_json::json!("x"),
                operation_id: None,
                expected_revision: None,
                expected_metadata_projection_revision: None,
            },
        )
        .await
        .unwrap();

    let params = ReadParams::default();
    let planned = transcript
        .api
        .get_transcript_path(&id)
        .await
        .unwrap()
        .expect("pending session has a planned transcript path");
    assert!(!planned.exists(), "首条 user 消息前不应落盘");
    let records = transcript
        .api
        .read_events(&TranscriptTarget::Session(id.clone()), &params)
        .await
        .unwrap();
    let metadata_names: Vec<&str> = records
        .iter()
        .filter(|record| {
            record.entry.get("type") == Some(&serde_json::json!("attachment"))
                && record
                    .entry
                    .get("subtype")
                    .and_then(serde_json::Value::as_str)
                    .is_some_and(|subtype| subtype.starts_with("metadata-change/"))
        })
        .filter_map(|record| record.entry.get("name").and_then(serde_json::Value::as_str))
        .collect();
    assert_eq!(
        metadata_names,
        vec![GIT_BRANCH, "note"],
        "内存 transcript 视图应保持条目写入顺序"
    );
    assert_eq!(stored_branch(&meta, &id).await.as_deref(), Some("branch-a"));

    sessions
        .api
        .append_message(&id, support::user_message("m1", "hello"), None)
        .await
        .unwrap();
    assert!(planned.exists(), "首条 user 消息应触发落盘");
}
