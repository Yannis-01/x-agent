use std::fs;

use super::*;

#[test]
fn rejects_relative_components_in_hook_worktree_paths() {
    let root = tempfile::tempdir().unwrap();
    let worktree = root.path().join("wt");
    fs::create_dir_all(&worktree).unwrap();
    let path = worktree.join("..").join("wt");
    assert!(validate_hook_worktree_path(root.path(), &path).is_err());
}

#[test]
fn allows_hook_worktrees_outside_the_repo_root() {
    let root = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    assert!(validate_hook_worktree_path(root.path(), outside.path()).is_ok());
}

#[cfg(unix)]
#[test]
fn rejects_symlinked_worktrees_under_the_repo_root() {
    use std::os::unix::fs::symlink;

    let root = tempfile::tempdir().unwrap();
    let actual = root.path().join("actual");
    let link = root.path().join("link");
    fs::create_dir_all(&actual).unwrap();
    symlink(&actual, &link).unwrap();
    assert!(validate_hook_worktree_path(root.path(), &link).is_err());
}
