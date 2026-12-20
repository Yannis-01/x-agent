//! 目录所在 git 仓库的检出目录：主检出与关联工作树（linked worktree）。
//!
//! 只做只读的落盘解析，不调用 Git 服务、不执行 git 命令：目录过滤不是 git 业务，闸门只在
//! 会话列表的一处；引入服务句柄会把 Git 插件拖成会话列表的硬依赖，而 Git 插件缺席时这里必须
//! 降级为「不展开」。
//!
//! 解析规则全部来自 git 的落盘格式：
//! - 从目录向上找 `.git`：是目录说明当前在主检出里，公共 git 目录就是它。
//! - 是文件的是 linked worktree 或子模块：文件首行 `gitdir: <路径>`；只有路径形如
//!   `<主检出>/.git/worktrees/<名>` 时才认作同一仓库的工作树，其余（子模块的 `modules/` 等）
//!   一律放弃，避免把子模块当成工作树。
//! - 工作树名单来自 `<公共 git 目录>/worktrees/<名>/gitdir`：内容是该工作树的 `.git` 文件路径，
//!   它的父目录就是工作树目录。
//!
//! 任何一步读不到都返回空列表：调用方据此退化为「只匹配目录自己」，不因为环境不是 git 就失败。

use std::path::{Path, PathBuf};

/// git 元数据目录名，也是 linked worktree 的 `.git` 文件里前缀标记的一段。
const GIT_DIR: &str = ".git";
/// worktree 名单在公共 git 目录下的子目录名。
const WORKTREES_DIR: &str = "worktrees";
/// 工作树名单里每个条目记录该工作树 `.git` 文件路径的文件名。
const GITDIR_FILE: &str = "gitdir";
/// linked worktree 的 `.git` 文件里指回公共 git 目录的前缀。
const GITDIR_PREFIX: &str = "gitdir:";

/// `directory` 所在仓库的全部检出目录（主检出 + 关联工作树）。
///
/// 返回值不含 `directory` 自身——它由目录过滤本身匹配；顺序按路径排序并去重。不在 git 仓库里、
/// 读不到 `.git`、或是子模块时返回空列表。
pub(super) fn checkouts_of(directory: &Path) -> Vec<PathBuf> {
    let Some(common) = common_git_dir(directory) else {
        return Vec::new();
    };
    let mut checkouts = Vec::new();
    // 公共 git 目录是 `<主检出>/.git`：父目录就是主检出。
    if let Some(root) = common.parent() {
        checkouts.push(root.to_path_buf());
    }
    checkouts.extend(linked_worktrees(&common));
    checkouts.sort();
    checkouts.dedup();
    checkouts
}

/// 公共 git 目录：向上找到第一个 `.git`，是目录就用它，是文件就按 `gitdir:` 反推。
fn common_git_dir(directory: &Path) -> Option<PathBuf> {
    for ancestor in directory.ancestors() {
        let candidate = ancestor.join(GIT_DIR);
        if candidate.is_dir() {
            return Some(candidate);
        }
        if candidate.is_file() {
            return common_git_dir_from_file(&candidate);
        }
    }
    None
}

/// linked worktree 的 `.git` 文件：只有 `gitdir:` 指回 `<主检出>/.git/worktrees/<名>` 时才认为
/// 与当前目录同属一个仓库，返回其中的公共 git 目录。子模块等其它布局返回 `None`。
fn common_git_dir_from_file(git_file: &Path) -> Option<PathBuf> {
    let target = gitdir_target(git_file)?;
    let target = git_file.parent()?.join(target);
    let mut prefix = PathBuf::new();
    let mut components = target.components();
    while let Some(component) = components.next() {
        prefix.push(component);
        if component.as_os_str() != GIT_DIR {
            continue;
        }
        if components
            .clone()
            .next()
            .is_some_and(|next| next.as_os_str() == WORKTREES_DIR)
        {
            return Some(prefix);
        }
    }
    None
}

/// 工作树名单：逐个读 `worktrees/<名>/gitdir` 得到工作树目录，读不到的条目跳过。
fn linked_worktrees(common: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(common.join(WORKTREES_DIR)) else {
        return Vec::new();
    };
    entries
        .filter_map(|entry| entry.ok())
        .filter_map(|entry| worktree_root(&entry.path().join(GITDIR_FILE)))
        .filter(|root| root.is_dir())
        .collect()
}

/// 一个工作树的 `.git` 文件指向 `<工作树>/.git`：父目录就是工作树目录。
fn worktree_root(gitdir_file: &Path) -> Option<PathBuf> {
    // 名单里的 `gitdir` 文件只写路径本身，不带 `gitdir:` 前缀（那个前缀在 linked worktree 自己的
    // `.git` 文件里）。
    let target = first_line(gitdir_file)?;
    let parent = target.parent()?;
    (!parent.as_os_str().is_empty()).then(|| parent.to_path_buf())
}

/// `.git` 文件首行 `gitdir: <路径>` 里的路径；没有这一行时返回 `None`。
fn gitdir_target(git_file: &Path) -> Option<PathBuf> {
    let text = first_line_text(git_file)?;
    let target = text.strip_prefix(GITDIR_PREFIX)?.trim();
    (!target.is_empty()).then(|| PathBuf::from(target))
}

/// 文件首行里的路径：空白与换行去掉后为空时返回 `None`。
fn first_line(file: &Path) -> Option<PathBuf> {
    let text = first_line_text(file)?;
    let path = text.trim();
    (!path.is_empty()).then(|| PathBuf::from(path))
}

/// 文件首行文本；读不到时返回 `None`。
fn first_line_text(file: &Path) -> Option<String> {
    std::fs::read_to_string(file)
        .ok()?
        .lines()
        .next()
        .map(str::to_owned)
}

#[cfg(test)]
#[path = "../../../tests/unit/codeagent/session/worktrees/tests.rs"]
mod tests;
