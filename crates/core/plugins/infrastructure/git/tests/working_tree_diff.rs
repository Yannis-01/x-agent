mod support;

use git_contracts::{
    GitDiffFormat, GitDiffRequest, GitDiffResult, GitError, GitFileDiff, GitFileStatus, GitProvider,
};
use std::{fs, path::Path, process::Command};
use support::{activate_git, git, init_test_repo};

fn request(cwd: &Path, format: GitDiffFormat, context_lines: u32) -> GitDiffRequest {
    GitDiffRequest {
        cwd: cwd.to_owned(),
        format,
        context_lines,
    }
}

fn file<'a>(diff: &'a GitDiffResult, name: &str) -> &'a GitFileDiff {
    diff.files
        .iter()
        .find(|f| f.path == Path::new(name))
        .unwrap()
}

#[tokio::test]
async fn compares_net_edits_against_head_in_the_requested_checkout() {
    let repo = init_test_repo();
    let root = repo.path();
    let (_runtime, activation, svc) = activate_git().await;
    git(root, &["config", "status.showUntrackedFiles", "no"]);
    git(root, &["worktree", "add", ".codeagent/worktrees/child"]);
    let child = root.join(".codeagent/worktrees/child");
    git(root, &["init", "nested"]);
    fs::write(root.join("nested/hidden"), "nested repository\n").unwrap();
    fs::write(root.join("README.md"), "main checkout\n").unwrap();
    fs::write(child.join("README.md"), "staged\n").unwrap();
    fs::write(child.join("src/lib.rs"), "staged but reverted\n").unwrap();
    git(&child, &["add", "."]);
    fs::write(child.join("src/lib.rs"), "pub fn ok() {}\n").unwrap();
    fs::write(child.join("README.md"), "final\nsecond\n").unwrap();
    fs::write(child.join("docs/新 文件.txt"), "new file\n").unwrap();
    let status_before = git(&child, &["status", "--porcelain", "-uall"]);
    let index = fs::read(root.join(".git/worktrees/child/index")).unwrap();
    let result = svc
        .get_working_tree_diff(request(&child.join("src"), GitDiffFormat::Patch, 3))
        .await
        .unwrap();
    assert_eq!(
        fs::canonicalize(result.current_root.clone()).unwrap(),
        fs::canonicalize(&child).unwrap()
    );
    assert!(!result.is_truncated);
    assert_eq!(result.files.len(), 2);
    let changed = file(&result, "README.md");
    assert_eq!(changed.status, GitFileStatus::Modified);
    assert_eq!((changed.additions, changed.deletions), (2, 1));
    let patch = changed.patch.as_deref().unwrap();
    assert!(patch.contains("-hello\n+final\n+second\n"));
    assert!(!patch.contains("staged"));
    assert!(changed.hunks.is_empty());
    let new = file(&result, "docs/新 文件.txt");
    assert_eq!(new.status, GitFileStatus::Untracked);
    assert!(new.patch.as_deref().unwrap().contains("+new file\n"));
    assert_eq!(
        fs::read(root.join(".git/worktrees/child/index")).unwrap(),
        index
    );
    assert_eq!(
        git(&child, &["status", "--porcelain", "-uall"]),
        status_before
    );
    let main = svc
        .get_working_tree_diff(request(root, GitDiffFormat::Patch, 3))
        .await
        .unwrap();
    assert_eq!(main.files.len(), 1);
    assert!(
        file(&main, "README.md")
            .patch
            .as_deref()
            .unwrap()
            .contains("+main checkout")
    );
    activation.deactivate().await.unwrap();
}

#[tokio::test]
async fn stats_include_renames_deletions_and_binary_files_without_content() {
    let repo = init_test_repo();
    let root = repo.path();
    let (_runtime, activation, svc) = activate_git().await;
    git(root, &["mv", "docs/guide.md", "docs/文 档.md"]);
    fs::remove_file(root.join("README.md")).unwrap();
    fs::write(root.join("src/lib.rs"), b"binary\0data").unwrap();
    fs::write(root.join("new.bin"), b"\0binary").unwrap();
    fs::write(root.join(".git/info/exclude"), "*.ignored\n").unwrap();
    fs::write(root.join("skip.ignored"), "ignored\n").unwrap();
    let stats = svc
        .get_working_tree_diff(request(root, GitDiffFormat::Stats, 0))
        .await
        .unwrap();
    assert_eq!(stats.files.len(), 4);
    assert!(
        stats
            .files
            .iter()
            .all(|f| f.hunks.is_empty() && f.patch.is_none())
    );
    let renamed = file(&stats, "docs/文 档.md");
    assert_eq!(renamed.status, GitFileStatus::Renamed);
    assert_eq!(
        renamed.old_path.as_deref(),
        Some(Path::new("docs/guide.md"))
    );
    let deleted = file(&stats, "README.md");
    assert_eq!(deleted.status, GitFileStatus::Deleted);
    assert_eq!((deleted.additions, deleted.deletions), (0, 1));
    let patch = svc
        .get_working_tree_diff(request(root, GitDiffFormat::Patch, 0))
        .await
        .unwrap();
    assert!(
        file(&patch, "docs/文 档.md")
            .patch
            .as_deref()
            .unwrap()
            .contains("rename from docs/guide.md")
    );
    for path in ["new.bin", "src/lib.rs"] {
        assert!(file(&stats, path).is_binary);
        let blob = file(&patch, path);
        assert!(blob.is_binary && blob.patch.is_none() && blob.hunks.is_empty());
    }
    activation.deactivate().await.unwrap();
}

#[tokio::test]
async fn unborn_head_and_context_preserve_unified_line_numbers_and_eof_markers() {
    let repo = tempfile::tempdir().unwrap();
    let root = repo.path();
    let (_runtime, activation, svc) = activate_git().await;
    assert_eq!(
        svc.get_working_tree_diff(request(root, GitDiffFormat::Stats, 0))
            .await
            .unwrap_err(),
        GitError::NotARepository
    );
    git(root, &["init", "-b", "main"]);
    git(root, &["config", "user.name", "Test"]);
    git(root, &["config", "user.email", "test@example.com"]);
    fs::write(root.join("one"), "a\nb\nc\nd\ne").unwrap();
    git(root, &["add", "one"]);
    fs::write(root.join("new"), "no newline").unwrap();
    let initial = svc
        .get_working_tree_diff(request(root, GitDiffFormat::Hunks, 1))
        .await
        .unwrap();
    assert_eq!(file(&initial, "one").status, GitFileStatus::Added);
    assert_eq!(file(&initial, "one").additions, 5);
    let new = &file(&initial, "new").hunks[0];
    assert_eq!(
        (new.old_start, new.old_lines, new.new_start, new.new_lines),
        (0, 0, 1, 1)
    );
    assert_eq!(new.lines, ["+no newline", "\\ No newline at end of file"]);
    git(root, &["commit", "-m", "init"]);
    fs::write(root.join("one"), "a\nchanged\nc\nd\nend").unwrap();
    let context = svc
        .get_working_tree_diff(request(root, GitDiffFormat::Hunks, 0))
        .await
        .unwrap();
    let edits = &file(&context, "one").hunks;
    assert_eq!(edits.len(), 2);
    assert_eq!(
        (
            edits[0].old_start,
            edits[0].old_lines,
            edits[0].new_start,
            edits[0].new_lines
        ),
        (2, 1, 2, 1)
    );
    assert_eq!(edits[0].lines, ["-b", "+changed"]);
    assert_eq!(
        edits[1].lines,
        [
            "-e",
            "\\ No newline at end of file",
            "+end",
            "\\ No newline at end of file"
        ]
    );
    let wide = svc
        .get_working_tree_diff(request(root, GitDiffFormat::Hunks, 1))
        .await
        .unwrap();
    let edits = &file(&wide, "one").hunks;
    assert_eq!(edits.len(), 1);
    assert_eq!(edits[0].lines[0], " a");
    activation.deactivate().await.unwrap();
}

#[tokio::test]
async fn reports_merge_conflict_contents_relative_to_ours() {
    let repo = init_test_repo();
    let root = repo.path();
    let (_runtime, activation, svc) = activate_git().await;
    git(root, &["checkout", "-b", "other"]);
    fs::write(root.join("README.md"), "theirs\n").unwrap();
    git(root, &["commit", "-am", "other"]);
    git(root, &["checkout", "main"]);
    fs::write(root.join("README.md"), "ours\n").unwrap();
    git(root, &["commit", "-am", "ours"]);
    let result = Command::new("git")
        .current_dir(root)
        .args(["merge", "other"])
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(1));
    let diff = svc
        .get_working_tree_diff(request(root, GitDiffFormat::Hunks, 3))
        .await
        .unwrap();
    assert_eq!(diff.files.len(), 1);
    let change = file(&diff, "README.md");
    assert_eq!(change.status, GitFileStatus::Modified);
    let lines = &change.hunks[0].lines;
    assert!(lines.iter().any(|line| line.starts_with("+<<<<<<<")));
    assert!(lines.iter().any(|line| line == " ours"));
    assert!(lines.iter().any(|line| line == "+theirs"));
    activation.deactivate().await.unwrap();
}

#[tokio::test]
async fn disables_external_diff_and_textconv_and_marks_oversized_content() {
    let repo = init_test_repo();
    let root = repo.path();
    let (_runtime, activation, svc) = activate_git().await;
    fs::write(
        root.join(".git/info/attributes"),
        "*.md diff=custom filter=custom\n",
    )
    .unwrap();
    for setting in [
        "diff.external",
        "diff.custom.command",
        "diff.custom.textconv",
        "filter.custom.process",
        "filter.custom.clean",
        "filter.custom.smudge",
    ] {
        git(root, &["config", setting, "echo invoked > invoked; exit 1"]);
    }
    git(root, &["config", "filter.custom.required", "true"]);
    fs::write(root.join("README.md"), "ok\n").unwrap();
    fs::write(root.join("new.md"), "new\n").unwrap();
    fs::write(root.join("large"), vec![b'a'; 1024 * 1024 + 1]).unwrap();
    fs::write(root.join("src/lib.rs"), vec![b'b'; 1024 * 1024 + 1]).unwrap();
    let diff = svc
        .get_working_tree_diff(request(root, GitDiffFormat::Patch, 3))
        .await
        .unwrap();
    assert!(!root.join("invoked").exists());
    assert!(
        file(&diff, "README.md")
            .patch
            .as_deref()
            .unwrap()
            .contains("+ok")
    );
    assert!(
        file(&diff, "new.md")
            .patch
            .as_deref()
            .unwrap()
            .contains("+new")
    );
    assert!(diff.is_truncated);
    for name in ["large", "src/lib.rs"] {
        let large = file(&diff, name);
        assert!(large.is_large_file && large.is_truncated);
        assert!(large.patch.is_none());
    }
    activation.deactivate().await.unwrap();
}

#[tokio::test]
async fn staged_deletions_recreated_on_disk_are_compared_once_without_altering_the_index() {
    let repo = init_test_repo();
    let root = repo.path();
    let (_runtime, activation, svc) = activate_git().await;
    git(root, &["rm", "--cached", "README.md", "docs/guide.md"]);
    fs::write(root.join("README.md"), "replacement\n").unwrap();
    fs::write(root.join(".git/info/attributes"), "*.md filter=custom\n").unwrap();
    git(
        root,
        &[
            "config",
            "filter.custom.clean",
            "echo invoked > invoked; cat",
        ],
    );
    let index = fs::read(root.join(".git/index")).unwrap();
    let diff = svc
        .get_working_tree_diff(request(root, GitDiffFormat::Patch, 1))
        .await
        .unwrap();
    assert!(!root.join("invoked").exists());
    assert_eq!(fs::read(root.join(".git/index")).unwrap(), index);
    assert_eq!(diff.files.len(), 1);
    let replacement = file(&diff, "README.md");
    assert_eq!(replacement.status, GitFileStatus::Modified);
    assert_eq!((replacement.additions, replacement.deletions), (1, 1));
    assert!(
        replacement
            .patch
            .as_deref()
            .unwrap()
            .contains("-hello\n+replacement")
    );
    activation.deactivate().await.unwrap();
}

#[tokio::test]
async fn file_count_overflow_is_an_explicit_error() {
    let repo = init_test_repo();
    let root = repo.path();
    let (_runtime, activation, svc) = activate_git().await;
    for id in 0..513 {
        fs::write(root.join(format!("file-{id}")), "").unwrap();
    }
    git(root, &["add", "."]);
    assert_eq!(
        svc.get_working_tree_diff(request(root, GitDiffFormat::Stats, 0))
            .await
            .unwrap_err(),
        GitError::DiffLimitExceeded
    );
    activation.deactivate().await.unwrap();
}

#[tokio::test]
async fn git_locations_from_the_host_cannot_redirect_a_checkout() {
    const CHILD_CWD: &str = "CODEAGENT_TEST_INHERITED_GIT_CHECKOUT";
    if let Some(cwd) = std::env::var_os(CHILD_CWD) {
        let cwd = Path::new(&cwd);
        let expected = cwd.parent().unwrap().canonicalize().unwrap();
        let (_runtime, activation, svc) = activate_git().await;
        let repo = svc.resolve_repo(cwd).await.unwrap().unwrap();
        assert_eq!(repo.current_root.canonicalize().unwrap(), expected);
        let diff = svc
            .get_working_tree_diff(request(cwd, GitDiffFormat::Patch, 0))
            .await
            .unwrap();
        assert_eq!(diff.current_root.canonicalize().unwrap(), expected);
        assert_eq!(diff.files.len(), 1);
        assert!(
            file(&diff, "README.md")
                .patch
                .as_deref()
                .unwrap()
                .contains("+child only")
        );
        activation.deactivate().await.unwrap();
        return;
    }

    let main = init_test_repo();
    let root = main.path();
    git(root, &["worktree", "add", ".codeagent/worktrees/child"]);
    let child = root.join(".codeagent/worktrees/child");
    fs::write(root.join("README.md"), "parent only\n").unwrap();
    fs::write(child.join("README.md"), "child only\n").unwrap();
    // Scope the deliberately contaminated environment to one child process.
    let run = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "git_locations_from_the_host_cannot_redirect_a_checkout",
        ])
        .env(CHILD_CWD, child.join("src"))
        .env("GIT_DIR", root.join(".git"))
        .env("GIT_WORK_TREE", root)
        .env("GIT_COMMON_DIR", root.join(".git"))
        .env("GIT_INDEX_FILE", root.join(".git/absent-index"))
        .env("GIT_OBJECT_DIRECTORY", root.join(".git/absent-objects"))
        .env("GIT_CEILING_DIRECTORIES", &child)
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&run.stdout);
    assert!(
        run.status.success() && stdout.contains("1 passed"),
        "{stdout}\n{}",
        String::from_utf8_lossy(&run.stderr)
    );
}

#[tokio::test]
async fn missing_or_broken_checkout_metadata_never_falls_back_to_parent_or_history() {
    let repo = init_test_repo();
    let root = repo.path();
    let (_runtime, activation, svc) = activate_git().await;
    git(root, &["worktree", "add", ".codeagent/worktrees/child"]);
    let child = root.join(".codeagent/worktrees/child");
    let nested = child.join("src/a/b");
    fs::create_dir_all(&nested).unwrap();
    fs::remove_file(child.join(".git")).unwrap();
    fs::write(root.join("README.md"), "parent only\n").unwrap();
    for cwd in [child, nested] {
        assert!(matches!(
            svc.get_working_tree_diff(request(&cwd, GitDiffFormat::Patch, 0))
                .await,
            Err(GitError::UnsafePath(_))
        ));
    }
    let broken = tempfile::tempdir().unwrap();
    fs::write(broken.path().join(".git"), "gitdir: missing\n").unwrap();
    assert!(matches!(
        svc.get_working_tree_diff(request(broken.path(), GitDiffFormat::Stats, 0))
            .await,
        Err(GitError::CommandFailed(_))
    ));
    fs::create_dir_all(root.join("src/.git")).unwrap();
    assert!(matches!(
        svc.get_working_tree_diff(request(&root.join("src"), GitDiffFormat::Stats, 0))
            .await,
        Err(GitError::CommandFailed(_))
    ));
    activation.deactivate().await.unwrap();
}

#[tokio::test]
async fn deleted_large_files_have_the_same_size_flags_in_stats_and_patch() {
    let repo = init_test_repo();
    let root = repo.path();
    let (_runtime, activation, svc) = activate_git().await;
    let name = "docs/删除 large.txt";
    fs::write(root.join(name), vec![b'a'; 1024 * 1024 + 1]).unwrap();
    git(root, &["add", "."]);
    git(root, &["commit", "-m", "large"]);
    fs::remove_file(root.join(name)).unwrap();
    fs::remove_file(root.join("README.md")).unwrap();
    for format in [GitDiffFormat::Stats, GitDiffFormat::Patch] {
        let diff = svc
            .get_working_tree_diff(request(root, format, 3))
            .await
            .unwrap();
        let removed = file(&diff, name);
        assert_eq!(removed.status, GitFileStatus::Deleted);
        assert!(removed.is_large_file && removed.is_truncated);
        assert!(removed.patch.is_none());
        assert!(!file(&diff, "README.md").is_large_file);
    }
    activation.deactivate().await.unwrap();
}

#[tokio::test]
async fn untracked_hard_links_do_not_expose_external_contents() {
    let repo = init_test_repo();
    let root = repo.path();
    let (_runtime, activation, svc) = activate_git().await;
    let other = tempfile::tempdir().unwrap();
    let private = other.path().join("private");
    fs::write(&private, "private data\n").unwrap();
    fs::create_dir_all(root.join("src/nested")).unwrap();
    fs::hard_link(&private, root.join("src/nested/hardlink")).unwrap();
    for format in [
        GitDiffFormat::Stats,
        GitDiffFormat::Patch,
        GitDiffFormat::Hunks,
    ] {
        let diff = svc
            .get_working_tree_diff(request(root, format, 1))
            .await
            .unwrap();
        let link = file(&diff, "src/nested/hardlink");
        assert!(link.is_truncated && link.patch.is_none() && link.hunks.is_empty());
        assert_eq!(link.additions, 0);
    }
    activation.deactivate().await.unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn nested_managed_checkout_symlink_cannot_redirect_to_main() {
    use std::os::unix::fs::symlink;
    let repo = init_test_repo();
    let root = repo.path();
    let (_runtime, activation, svc) = activate_git().await;
    git(root, &["worktree", "add", ".codeagent/worktrees/child"]);
    let nested = root.join(".codeagent/worktrees/child/src/deep");
    fs::create_dir_all(&nested).unwrap();
    symlink(root, nested.join("redirect")).unwrap();
    let redirected = nested.join("redirect/src");
    assert!(matches!(
        svc.get_working_tree_diff(request(&redirected, GitDiffFormat::Patch, 1))
            .await,
        Err(GitError::UnsafePath(_))
    ));
    activation.deactivate().await.unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn links_never_expose_files_outside_the_checkout() {
    use std::os::unix::fs::symlink;
    let repo = init_test_repo();
    let root = repo.path();
    let (_runtime, activation, svc) = activate_git().await;
    let other = tempfile::tempdir().unwrap();
    let private = other.path().join("private");
    fs::write(&private, "private data\n").unwrap();
    symlink(&private, root.join("new-link")).unwrap();
    symlink(other.path(), root.join("new-dir")).unwrap();
    fs::remove_file(root.join("README.md")).unwrap();
    symlink(&private, root.join("README.md")).unwrap();
    let diff = svc
        .get_working_tree_diff(request(root, GitDiffFormat::Patch, 1))
        .await
        .unwrap();
    assert!(file(&diff, "new-link").is_truncated);
    assert!(file(&diff, "new-dir").is_truncated);
    assert!(diff.files.iter().all(|f| {
        !f.patch
            .as_deref()
            .unwrap_or_default()
            .contains("private data")
    }));
    activation.deactivate().await.unwrap();
}
