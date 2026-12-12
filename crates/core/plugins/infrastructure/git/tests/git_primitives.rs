use codeagent_plugin_git::{Activation, Factory, GitPlugin, GitPluginConfig};
use cordis_plugin_sdk::Runtime;
use git_contracts::{
    CreateWorktreeRequest, CreatedWorktree, GitError, GitProvider, GitService, RemoveWorktreeMode,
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

async fn activate_git() -> (Runtime, Activation, GitService) {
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

    (runtime, activation, svc)
}

#[tokio::test]
async fn worktree_lifecycle_enforces_clean_gate_sparse_and_watcher() {
    let repo_dir = init_test_repo();
    let (_runtime, activation, svc) = activate_git().await;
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
    assert_eq!(git(repo_dir.path(), &["status", "--porcelain"]), "");
    git(repo_dir.path(), &["add", "-A"]);
    assert_eq!(
        git(repo_dir.path(), &["diff", "--cached", "--name-only"]),
        ""
    );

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

    // A missing checkout may have been moved. Preserve its registration and
    // branch instead of pruning the index and resetting an existing ref.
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
        .expect("recreating after a deleted worktree should choose an available name");
    assert_eq!(recreated_orphan.worktree_name, "orphan-1_r2");
    assert!(
        svc.list_worktrees(repo_dir.path())
            .await
            .unwrap()
            .iter()
            .any(|wt| wt.path == orphan.worktree_path && wt.prunable)
    );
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

fn create_request(repo: &Path, name: &str) -> CreateWorktreeRequest {
    CreateWorktreeRequest {
        repo_root: repo.to_owned(),
        worktree_name: name.to_owned(),
        base_branch: None,
        sparse_paths: vec![],
        retry_on_conflict: true,
    }
}

fn remove_request(created: &CreatedWorktree) -> RemoveWorktreeRequest {
    RemoveWorktreeRequest {
        repo_root: created.repo_root.clone(),
        worktree_path: created.worktree_path.clone(),
        base_ref: Some(created.base_commit.clone()),
        mode: RemoveWorktreeMode::Force,
        scope: RemoveWorktreeScope::ActiveEntry,
    }
}

#[tokio::test]
async fn force_requires_registered_unlocked_checkout_and_matching_branch() {
    let repo = init_test_repo();
    let (_runtime, activation, svc) = activate_git().await;
    let created = svc
        .create_worktree(create_request(repo.path(), "managed"))
        .await
        .unwrap();
    let target = &created.worktree_path;
    let path = target.to_str().unwrap();
    let file = target.join("local.txt");
    std::fs::write(&file, "local").unwrap();
    git(repo.path(), &["worktree", "lock", path]);
    assert!(matches!(
        svc.remove_worktree(remove_request(&created)).await,
        Err(GitError::UnsafePath(_))
    ));
    assert!(file.exists());
    git(repo.path(), &["worktree", "unlock", path]);
    git(target, &["checkout", "-b", "worktree-personal"]);
    assert!(matches!(
        svc.remove_worktree(remove_request(&created)).await,
        Err(GitError::UnsafePath(_))
    ));
    assert!(file.exists());
    git(target, &["checkout", &created.worktree_branch]);
    assert!(
        svc.remove_worktree(remove_request(&created))
            .await
            .unwrap()
            .branch_deleted
    );
    assert_eq!(
        git(repo.path(), &["rev-parse", "worktree-personal"]),
        created.base_commit
    );

    // The persisted path now denotes a plain directory and then a foreign repo.
    std::fs::create_dir(target).unwrap();
    std::fs::write(&file, "unrelated").unwrap();
    assert!(svc.remove_worktree(remove_request(&created)).await.is_err());
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "unrelated");
    git(target, &["init", "-b", &created.worktree_branch]);
    assert!(svc.remove_worktree(remove_request(&created)).await.is_err());
    assert!(file.exists());
    activation.deactivate().await.unwrap();
}

#[tokio::test]
async fn clean_removal_protects_hidden_untracked_files_and_uses_pinned_base() {
    let repo = init_test_repo();
    let (_runtime, activation, svc) = activate_git().await;
    let root = repo.path();
    let main = git(root, &["rev-parse", "HEAD"]);
    git(root, &["checkout", "-b", "topic"]);
    git(root, &["commit", "--allow-empty", "-m", "topic only"]);
    let topic = git(root, &["rev-parse", "HEAD"]);
    git(root, &["checkout", "main"]);
    git(root, &["config", "status.showUntrackedFiles", "no"]);
    let mut req = create_request(root, "base");
    req.base_branch = Some("topic".into());
    let created = svc.create_worktree(req).await.unwrap();
    assert_eq!(created.original_head_commit, main);
    assert_eq!(created.base_commit, topic);
    assert_eq!(git(&created.worktree_path, &["rev-parse", "HEAD"]), topic);
    let mut request = remove_request(&created);
    request.mode = RemoveWorktreeMode::CleanOnly;
    let file = created.worktree_path.join("new.txt");
    std::fs::write(&file, "keep").unwrap();
    assert!(
        svc.get_status(&created.worktree_path, true)
            .await
            .unwrap()
            .unwrap()
            .dirty
    );
    assert!(matches!(
        svc.remove_worktree(request.clone()).await,
        Err(GitError::DirtyWorktree {
            changed_files: 1,
            commits: 0
        })
    ));
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "keep");
    std::fs::remove_file(file).unwrap();
    let result = svc.remove_worktree(request).await.unwrap();
    assert!(result.removed);
    assert!(!result.branch_deleted, "topic is not merged into main");
    assert_eq!(git(root, &["rev-parse", &created.worktree_branch]), topic);
    activation.deactivate().await.unwrap();
}

#[tokio::test]
async fn conflicts_and_sparse_rollback_preserve_existing_refs_and_ignore_rules() {
    let repo = init_test_repo();
    let (_runtime, activation, svc) = activate_git().await;
    let root = repo.path();
    let container = root.join(".codeagent/worktrees");
    std::fs::create_dir_all(&container).unwrap();
    let ignore = container.join(".gitignore");
    std::fs::write(&ignore, "personal/\n").unwrap();
    git(root, &["checkout", "-b", "worktree-feature"]);
    git(root, &["commit", "--allow-empty", "-m", "user changes"]);
    let original = git(root, &["rev-parse", "HEAD"]);
    git(root, &["branch", "worktree-feature_r2"]);
    git(root, &["checkout", "main"]);
    let mut req = create_request(root, "feature");
    req.retry_on_conflict = false;
    assert!(svc.create_worktree(req.clone()).await.is_err());
    req.retry_on_conflict = true;
    req.sparse_paths = vec!["../invalid".into()];
    assert!(svc.create_worktree(req.clone()).await.is_err());
    assert!(!container.join("feature_r3").exists());
    assert_eq!(git(root, &["branch", "--list", "worktree-feature_r3"]), "");
    req.sparse_paths.clear();
    let created = svc.create_worktree(req).await.unwrap();
    assert_eq!(created.worktree_name, "feature_r3");
    assert_eq!(git(root, &["rev-parse", "worktree-feature"]), original);
    assert_eq!(git(root, &["rev-parse", "worktree-feature_r2"]), original);
    assert_eq!(std::fs::read_to_string(ignore).unwrap(), "personal/\n");
    activation.deactivate().await.unwrap();
}

#[tokio::test]
async fn managed_slug_uses_the_full_path_and_unmanaged_branch_names_are_preserved() {
    let repo = init_test_repo();
    let (_runtime, activation, svc) = activate_git().await;
    let root = repo.path();
    let created = svc
        .create_worktree(create_request(root, "feature/docs"))
        .await
        .unwrap();
    let target = &created.worktree_path;
    git(target, &["checkout", "-b", "worktree-docs"]);
    assert!(matches!(
        svc.remove_worktree(remove_request(&created)).await,
        Err(GitError::UnsafePath(_))
    ));
    git(target, &["checkout", &created.worktree_branch]);
    assert!(
        svc.remove_worktree(remove_request(&created))
            .await
            .unwrap()
            .branch_deleted
    );

    // A branch prefix alone does not grant permission to delete a personal ref.
    git(root, &["worktree", "add", "personal", "worktree-docs"]);
    let mut personal = remove_request(&created);
    personal.worktree_path = created.repo_root.join("personal");
    let outcome = svc.remove_worktree(personal).await.unwrap();
    assert!(outcome.removed && !outcome.branch_deleted);
    assert_eq!(
        git(root, &["rev-parse", "worktree-docs"]),
        created.base_commit
    );
    activation.deactivate().await.unwrap();
}

#[tokio::test]
async fn clean_removal_protects_ignored_local_files_and_force_preserves_shared_refs() {
    let repo = init_test_repo();
    let (_runtime, activation, svc) = activate_git().await;
    let root = repo.path();
    std::fs::write(root.join(".git/info/exclude"), ".env\n").unwrap();
    let created = svc
        .create_worktree(create_request(root, "local"))
        .await
        .unwrap();
    let file = created.worktree_path.join(".env");
    std::fs::write(&file, "local settings").unwrap();
    let mut request = remove_request(&created);
    request.mode = RemoveWorktreeMode::CleanOnly;
    assert!(matches!(
        svc.remove_worktree(request.clone()).await,
        Err(GitError::DirtyWorktree {
            changed_files: 1,
            commits: 0
        })
    ));
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "local settings");
    git(
        root,
        &[
            "worktree",
            "add",
            "--force",
            "shared",
            &created.worktree_branch,
        ],
    );
    request.mode = RemoveWorktreeMode::Force;
    let removed = svc.remove_worktree(request).await.unwrap();
    assert!(removed.removed && !removed.branch_deleted);
    assert_eq!(
        git(&root.join("shared"), &["rev-parse", "HEAD"]),
        created.base_commit
    );
    activation.deactivate().await.unwrap();
}

#[tokio::test]
async fn failed_post_checkout_does_not_discard_files_during_sparse_rollback() {
    let repo = init_test_repo();
    let (_runtime, activation, svc) = activate_git().await;
    let root = repo.path();
    let hooks = root.join("test-hooks");
    std::fs::create_dir(&hooks).unwrap();
    let hook = hooks.join("post-checkout");
    std::fs::write(&hook, "#!/bin/sh\necho keep > local.txt\nexit 1\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    git(root, &["config", "core.hooksPath", hooks.to_str().unwrap()]);
    let mut req = create_request(root, "hook");
    req.sparse_paths = vec!["src".into()];
    let failed = svc.create_worktree(req).await.unwrap_err();
    assert!(failed.to_string().contains("worktree-hook"), "{failed}");
    let wt = root.join(".codeagent/worktrees/hook");
    assert_eq!(
        std::fs::read_to_string(wt.join("local.txt"))
            .unwrap()
            .trim(),
        "keep"
    );
    assert_eq!(git(&wt, &["branch", "--show-current"]), "worktree-hook");
    activation.deactivate().await.unwrap();
}
