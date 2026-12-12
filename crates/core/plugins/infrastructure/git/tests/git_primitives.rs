use codeagent_plugin_git::{Factory, GitPlugin, GitPluginConfig};
use cordis_plugin_sdk::Runtime;
use git_contracts::{
    CreateWorktreeRequest, GitError, GitProvider, GitService, RemoveWorktreeMode,
    RemoveWorktreeRequest, RemoveWorktreeScope,
};
use std::path::Path;
use std::process::Command;
use tokio::sync::mpsc;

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

fn init_test_repo() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    git(root, &["init", "-b", "main"]);
    git(root, &["config", "user.email", "test@example.com"]);
    git(root, &["config", "user.name", "Test User"]);
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::create_dir_all(root.join("docs")).unwrap();
    std::fs::write(root.join("README.md"), "hello\n").unwrap();
    std::fs::write(root.join("src/lib.rs"), "pub fn ok() {}\n").unwrap();
    std::fs::write(root.join("docs/guide.md"), "guide\n").unwrap();
    git(root, &["add", "."]);
    git(root, &["commit", "-m", "init"]);
    dir
}

#[tokio::test]
async fn worktree_lifecycle_enforces_clean_gate_sparse_and_watcher() {
    let repo_dir = init_test_repo();
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let ctx = runtime.context();
    let activation = Factory
        .activate(&ctx, GitPlugin, GitPluginConfig::default())
        .await
        .unwrap();
    let svc = ctx
        .get::<GitService>()
        .unwrap()
        .call(|s, _| s.clone())
        .unwrap();

    // Resolve repo from subdirectory
    let sub_info = svc
        .resolve_repo(&repo_dir.path().join("src"))
        .await
        .unwrap()
        .expect("repo info");
    assert_eq!(sub_info.current_branch.as_deref(), Some("main"));
    assert!(!sub_info.is_linked_worktree);

    // Watch HEAD updates
    let (head_tx, mut head_rx) = mpsc::unbounded_channel();
    let _watch = svc
        .watch_git_head(repo_dir.path(), head_tx)
        .await
        .expect("watch git HEAD");

    // Create normal worktree + conflict retry (_r2)
    let created = svc
        .create_worktree(CreateWorktreeRequest {
            repo_root: repo_dir.path().to_path_buf(),
            worktree_name: "feat-1".to_owned(),
            base_branch: None,
            sparse_paths: Vec::new(),
            retry_on_conflict: true,
        })
        .await
        .unwrap();
    assert!(created.worktree_path.exists());
    assert_eq!(created.worktree_branch, "worktree-feat-1");

    let wt_info = svc
        .resolve_repo(&created.worktree_path)
        .await
        .unwrap()
        .expect("linked worktree");
    assert!(wt_info.is_linked_worktree);
    assert_eq!(wt_info.repo_root, sub_info.repo_root);

    let retried = svc
        .create_worktree(CreateWorktreeRequest {
            repo_root: repo_dir.path().to_path_buf(),
            worktree_name: "feat-1".to_owned(),
            base_branch: None,
            sparse_paths: Vec::new(),
            retry_on_conflict: true,
        })
        .await
        .unwrap();
    assert_eq!(retried.worktree_name, "feat-1_r2");

    // Create 3-step sparse worktree
    let sparse = svc
        .create_worktree(CreateWorktreeRequest {
            repo_root: repo_dir.path().to_path_buf(),
            worktree_name: "sparse-only".to_owned(),
            base_branch: None,
            sparse_paths: vec!["src".to_owned()],
            retry_on_conflict: false,
        })
        .await
        .unwrap();
    assert!(sparse.used_sparse_paths);
    assert!(sparse.worktree_path.join("src/lib.rs").exists());
    assert!(!sparse.worktree_path.join("docs/guide.md").exists());

    // Fail-closed CleanOnly rejection when dirty
    std::fs::write(created.worktree_path.join("dirty.txt"), "untracked").unwrap();
    let status = svc
        .get_status(&created.worktree_path, true)
        .await
        .unwrap()
        .unwrap();
    assert!(status.dirty);
    assert_eq!(status.untracked_count, 1);

    let err = svc
        .remove_worktree(RemoveWorktreeRequest {
            repo_root: repo_dir.path().to_path_buf(),
            worktree_path: created.worktree_path.clone(),
            base_ref: Some(created.original_head_commit.clone()),
            mode: RemoveWorktreeMode::CleanOnly,
            scope: RemoveWorktreeScope::Whitelist,
        })
        .await
        .unwrap_err();
    assert!(matches!(
        err,
        GitError::DirtyWorktree {
            changed_files: 1,
            commits: 0
        }
    ));

    // Whitelist rejects removing repo root even under Force
    let unsafe_err = svc
        .remove_worktree(RemoveWorktreeRequest {
            repo_root: repo_dir.path().to_path_buf(),
            worktree_path: repo_dir.path().to_path_buf(),
            base_ref: None,
            mode: RemoveWorktreeMode::Force,
            scope: RemoveWorktreeScope::Whitelist,
        })
        .await
        .unwrap_err();
    assert!(matches!(unsafe_err, GitError::UnsafePath(_)));

    // Clean worktree removes via CleanOnly, dirty one removes via Force
    let clean_res = svc
        .remove_worktree(RemoveWorktreeRequest {
            repo_root: repo_dir.path().to_path_buf(),
            worktree_path: retried.worktree_path.clone(),
            base_ref: Some(retried.original_head_commit.clone()),
            mode: RemoveWorktreeMode::CleanOnly,
            scope: RemoveWorktreeScope::Whitelist,
        })
        .await
        .unwrap();
    assert!(clean_res.removed);
    assert!(!retried.worktree_path.exists());

    let forced_res = svc
        .remove_worktree(RemoveWorktreeRequest {
            repo_root: repo_dir.path().to_path_buf(),
            worktree_path: created.worktree_path.clone(),
            base_ref: Some(created.original_head_commit.clone()),
            mode: RemoveWorktreeMode::Force,
            scope: RemoveWorktreeScope::Whitelist,
        })
        .await
        .unwrap();
    assert!(forced_res.removed);

    let sparse_res = svc
        .remove_worktree(RemoveWorktreeRequest {
            repo_root: repo_dir.path().to_path_buf(),
            worktree_path: sparse.worktree_path.clone(),
            base_ref: Some(sparse.original_head_commit.clone()),
            mode: RemoveWorktreeMode::CleanOnly,
            scope: RemoveWorktreeScope::Whitelist,
        })
        .await
        .unwrap();
    assert!(sparse_res.removed);

    // Manually deleted worktree leaving an orphan branch resets cleanly with `-B` (F-GIT-02)
    let orphan = svc
        .create_worktree(CreateWorktreeRequest {
            repo_root: repo_dir.path().to_path_buf(),
            worktree_name: "orphan-1".to_owned(),
            base_branch: None,
            sparse_paths: Vec::new(),
            retry_on_conflict: true,
        })
        .await
        .unwrap();
    std::fs::remove_dir_all(&orphan.worktree_path).unwrap();
    let recreated_orphan = svc
        .create_worktree(CreateWorktreeRequest {
            repo_root: repo_dir.path().to_path_buf(),
            worktree_name: "orphan-1".to_owned(),
            base_branch: None,
            sparse_paths: Vec::new(),
            retry_on_conflict: true,
        })
        .await
        .expect("recreating after deleted worktree must reset orphan branch instead of failing");
    assert_eq!(recreated_orphan.worktree_name, "orphan-1");
    assert!(recreated_orphan.worktree_path.is_dir());
    svc.remove_worktree(RemoveWorktreeRequest {
        repo_root: repo_dir.path().to_path_buf(),
        worktree_path: recreated_orphan.worktree_path,
        base_ref: Some(recreated_orphan.original_head_commit),
        mode: RemoveWorktreeMode::CleanOnly,
        scope: RemoveWorktreeScope::Whitelist,
    })
    .await
    .unwrap();

    // Switch branch in main repo triggers watcher
    git(repo_dir.path(), &["checkout", "-b", "topic-watch"]);
    let head_evt = tokio::time::timeout(std::time::Duration::from_secs(3), head_rx.recv())
        .await
        .expect("watcher timeout")
        .expect("head changed event");
    assert_eq!(head_evt.branch.as_deref(), Some("topic-watch"));

    activation.deactivate().await.unwrap();
}
