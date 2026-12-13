//! Resolve the requested checkout without crossing a damaged repository boundary.
use crate::{
    exec::{canonicalize_clean, strip_verbatim_prefix},
    repo::RepoResolver,
};
use git_contracts::{GitError, RepoInfo};
use std::path::Path;

fn broken() -> GitError {
    GitError::CommandFailed("could not resolve working tree metadata".into())
}

fn unsafe_path() -> GitError {
    GitError::UnsafePath("working directory crosses a checkout boundary".into())
}

fn managed_container(path: &Path) -> bool {
    let Some(parent) = path.parent() else {
        return false;
    };
    let matches = |dir: &Path, expected: &str| {
        dir.file_name()
            .and_then(|s| s.to_str())
            .is_some_and(|name| {
                name == expected || cfg!(windows) && name.eq_ignore_ascii_case(expected)
            })
    };
    matches(path, "worktrees") && matches(parent, ".codeagent")
}

pub(super) async fn resolve(resolver: &RepoResolver, cwd: &Path) -> Result<RepoInfo, GitError> {
    let clean = canonicalize_clean(cwd)?;
    let requested = std::path::absolute(cwd)
        .map(strip_verbatim_prefix)
        .map_err(|e| GitError::Io(e.to_string()))?;
    // Check the lexical path as well. A symlink or junction below a managed
    // checkout must not redirect discovery to some other checkout.
    for container in requested.ancestors().filter(|p| managed_container(p)) {
        let parent = container
            .parent()
            .and_then(Path::parent)
            .ok_or_else(unsafe_path)?;
        let tail = requested.strip_prefix(parent).map_err(|_| unsafe_path())?;
        if canonicalize_clean(parent)?.join(tail) != clean {
            return Err(unsafe_path());
        }
    }

    let repo = resolver.resolve_repo(&clean).await?;
    // Git can skip a broken nested .git directory and discover its parent,
    // or fail discovery altogether. Neither case is a plain non-Git folder.
    for ancestor in clean.ancestors() {
        if repo.as_ref().is_some_and(|r| r.current_root == ancestor) {
            break;
        }
        if managed_container(ancestor) {
            return Err(unsafe_path());
        }
        match ancestor.join(".git").symlink_metadata() {
            Ok(_) => return Err(broken()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(GitError::Io(e.to_string())),
        }
    }
    let repo = repo.ok_or(GitError::NotARepository)?;
    if !clean.starts_with(&repo.current_root) {
        return Err(unsafe_path());
    }
    if repo.head_commit.is_none() && repo.current_branch.is_none() {
        return Err(broken());
    }
    Ok(repo)
}
