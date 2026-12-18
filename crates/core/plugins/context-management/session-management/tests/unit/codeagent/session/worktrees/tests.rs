//! git 工作树落盘布局的解析：主检出、linked worktree、子模块与非仓库目录。

use super::*;

/// 在 `root` 下造一个主检出的最小落盘布局：`<root>/.git/` 目录。
fn main_checkout(root: &Path) {
    std::fs::create_dir_all(root.join(".git").join("worktrees")).unwrap();
}

/// 在 `worktree` 下造一个 linked worktree 的 `.git` 文件，并在主检出的工作树名单里登记它。
fn linked_worktree(main: &Path, worktree: &Path, name: &str) {
    std::fs::create_dir_all(worktree).unwrap();
    let git_file = worktree.join(".git");
    std::fs::write(
        &git_file,
        format!(
            "gitdir: {}",
            main.join(".git").join("worktrees").join(name).display()
        ),
    )
    .unwrap();
    let entry = main.join(".git").join("worktrees").join(name);
    std::fs::create_dir_all(&entry).unwrap();
    std::fs::write(entry.join("gitdir"), format!("{}\n", git_file.display())).unwrap();
}

#[test]
fn a_plain_directory_is_not_a_git_checkout() {
    // 临时目录可能落在某个仓库里（CI 的检出目录），所以这里用一条确定不存在的绝对路径。
    assert!(checkouts_of(Path::new("/no-such-repository-3f2a")).is_empty());
}

#[test]
fn the_main_checkout_lists_every_linked_worktree() {
    let dir = tempfile::tempdir().unwrap();
    let main = dir.path().join("repo");
    let linked = dir.path().join("repo-worktree");
    main_checkout(&main);
    linked_worktree(&main, &linked, "agent-a1");

    let checkouts = checkouts_of(&main);
    assert!(checkouts.contains(&main), "{checkouts:?}");
    assert!(checkouts.contains(&linked), "{checkouts:?}");
    assert_eq!(checkouts.len(), 2_usize, "{checkouts:?}");
}

#[test]
fn a_linked_worktree_finds_the_main_checkout_too() {
    let dir = tempfile::tempdir().unwrap();
    let main = dir.path().join("repo");
    let linked = dir.path().join("repo-worktree");
    main_checkout(&main);
    linked_worktree(&main, &linked, "agent-a1");

    // 从 linked worktree 的子目录问：向上找到的是它的 `.git` 文件，再由 `gitdir:` 反推主检出。
    let nested = linked.join("src");
    std::fs::create_dir_all(&nested).unwrap();
    let checkouts = checkouts_of(&nested);
    assert!(checkouts.contains(&main), "{checkouts:?}");
    assert!(checkouts.contains(&linked), "{checkouts:?}");
}

#[test]
fn a_submodule_is_not_treated_as_a_worktree() {
    let dir = tempfile::tempdir().unwrap();
    let submodule = dir.path().join("repo").join("vendor").join("dep");
    std::fs::create_dir_all(&submodule).unwrap();
    // 子模块的 `.git` 文件指回 `modules/`，不在 `worktrees/` 下。
    std::fs::write(
        submodule.join(".git"),
        "gitdir: ../../.git/modules/vendor/dep\n",
    )
    .unwrap();
    assert!(checkouts_of(&submodule).is_empty());
}

#[test]
fn a_broken_layout_degrades_to_an_empty_list() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path().join("repo");
    std::fs::create_dir_all(repo.join(".git")).unwrap();
    // 没有 `worktrees/` 子目录：只有主检出自己。
    let checkouts = checkouts_of(&repo);
    assert_eq!(
        checkouts,
        vec![repo.clone()],
        "a repository without worktrees lists its own checkout"
    );
}
