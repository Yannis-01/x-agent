use crate::{
    exec::{GitExec, READ_TIMEOUT, WRITE_TIMEOUT, canonicalize_clean},
    repo::{RepoResolver, read_current_branch, read_head_commit},
};
use git_contracts::{
    CreateWorktreeRequest, CreatedWorktree, GitError, RemoveWorktreeMode, RemoveWorktreeOutcome,
    RemoveWorktreeRequest, RemoveWorktreeScope, WorktreeDirtyCheck, WorktreeInfo,
    branch_name_for_slug, is_whitelisted_worktree_path, retry_slug, validate_product_slug,
    worktree_path_for,
};
use std::{
    fs::{File, OpenOptions},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

struct GitWorktreeLease {
    file: File,
}

impl GitWorktreeLease {
    async fn acquire(common_git_dir: &Path, budget: Duration) -> Result<Self, GitError> {
        let lock_path = common_git_dir.join("codeagent-worktree.lock");
        let deadline = Instant::now() + budget;
        loop {
            let path_clone = lock_path.clone();
            let attempt = tokio::task::spawn_blocking(move || -> std::io::Result<Option<File>> {
                let file = OpenOptions::new()
                    .create(true)
                    .read(true)
                    .write(true)
                    .open(&path_clone)?;
                match file.try_lock() {
                    Ok(()) => Ok(Some(file)),
                    Err(std::fs::TryLockError::WouldBlock) => Ok(None),
                    Err(std::fs::TryLockError::Error(err)) => Err(err),
                }
            })
            .await
            .map_err(|err| GitError::Io(err.to_string()))?
            .map_err(|err| GitError::Io(err.to_string()))?;

            if let Some(file) = attempt {
                return Ok(Self { file });
            }
            if Instant::now() >= deadline {
                return Err(GitError::LockTimeout);
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }
}

impl Drop for GitWorktreeLease {
    fn drop(&mut self) {
        let _ = self.file.unlock();
    }
}

pub async fn list_worktrees(
    exec: &GitExec,
    resolver: &RepoResolver,
    repo_root: &Path,
) -> Result<Vec<WorktreeInfo>, GitError> {
    let repo = resolver
        .resolve_repo(repo_root)
        .await?
        .ok_or(GitError::NotARepository)?;
    let out = exec
        .run_checked(
            &repo.repo_root,
            ["worktree", "list", "--porcelain"],
            READ_TIMEOUT,
            true,
        )
        .await?;

    let mut result = Vec::new();
    let mut current_path: Option<PathBuf> = None;
    let mut head_commit: Option<String> = None;
    let mut branch: Option<String> = None;
    let mut is_bare = false;
    let mut locked = false;
    let mut prunable = false;

    for line in out.lines().chain(std::iter::once("")) {
        if line.is_empty() {
            if let Some(path) = current_path.take() {
                let clean = if path.exists() {
                    canonicalize_clean(&path).unwrap_or(path)
                } else {
                    path
                };
                let is_main = clean == repo.repo_root;
                result.push(WorktreeInfo {
                    path: clean,
                    head_commit: head_commit.take(),
                    branch: branch.take(),
                    is_main,
                    is_bare,
                    locked,
                    prunable,
                });
                is_bare = false;
                locked = false;
                prunable = false;
            }
            continue;
        }
        if let Some(rest) = line.strip_prefix("worktree ") {
            current_path = Some(PathBuf::from(rest.trim()));
        } else if let Some(rest) = line.strip_prefix("HEAD ") {
            head_commit = Some(rest.trim().to_owned());
        } else if let Some(rest) = line.strip_prefix("branch ") {
            let raw = rest.trim();
            branch = Some(raw.strip_prefix("refs/heads/").unwrap_or(raw).to_owned());
        } else if line == "bare" {
            is_bare = true;
        } else if line == "locked" || line.starts_with("locked ") {
            locked = true;
        } else if line == "prunable" || line.starts_with("prunable ") {
            prunable = true;
        }
    }
    Ok(result)
}

pub async fn create_worktree(
    exec: &GitExec,
    resolver: &RepoResolver,
    req: CreateWorktreeRequest,
    lock_budget: Duration,
) -> Result<CreatedWorktree, GitError> {
    let repo = resolver
        .resolve_repo(&req.repo_root)
        .await?
        .ok_or(GitError::NotARepository)?;
    validate_product_slug(&req.worktree_name)?;
    let _lease = GitWorktreeLease::acquire(&repo.common_dir, lock_budget).await?;

    let original_branch = read_current_branch(exec, &repo.repo_root)
        .await?
        .unwrap_or_else(|| "HEAD".to_owned());
    let original_head_commit = read_head_commit(exec, &repo.repo_root)
        .await?
        .ok_or_else(|| GitError::CommandFailed("repository has no HEAD commit".to_owned()))?;
    let base_ref = req
        .base_branch
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("HEAD");

    let mut slug = req.worktree_name.clone();
    let mut worktree_path = worktree_path_for(&repo.repo_root, &slug)?;
    let mut worktree_branch = branch_name_for_slug(&slug);

    // Prune deleted worktree entries so orphan branches can be safely reset with `-B` (F-GIT-02),
    // and only treat directories on disk or active checked-out worktrees as conflicts.
    let _ = exec
        .run(&repo.repo_root, ["worktree", "prune"], WRITE_TIMEOUT, false)
        .await;
    let active_wts = list_worktrees(exec, resolver, &repo.repo_root)
        .await
        .unwrap_or_default();
    let branch_in_active_wt = |b: &str| {
        active_wts
            .iter()
            .any(|w| w.path.exists() && w.branch.as_deref() == Some(b))
    };

    if req.retry_on_conflict && (worktree_path.exists() || branch_in_active_wt(&worktree_branch)) {
        slug = retry_slug(&slug, 2)?;
        worktree_path = worktree_path_for(&repo.repo_root, &slug)?;
        worktree_branch = branch_name_for_slug(&slug);
    }

    if let Some(parent) = worktree_path.parent() {
        tokio::fs::create_dir_all(parent)
            .await
            .map_err(|err| GitError::Io(err.to_string()))?;
    }

    let path_str = worktree_path
        .to_str()
        .ok_or_else(|| GitError::UnsafePath("non-UTF8 worktree path".to_owned()))?
        .to_owned();

    let used_sparse_paths = !req.sparse_paths.is_empty();
    if !used_sparse_paths {
        exec.run_checked(
            &repo.repo_root,
            [
                "worktree",
                "add",
                "-B",
                &worktree_branch,
                &path_str,
                base_ref,
            ],
            WRITE_TIMEOUT,
            false,
        )
        .await?;
    } else {
        // 3-step sparse checkout with automatic rollback on sparse/checkout failure.
        exec.run_checked(
            &repo.repo_root,
            [
                "worktree",
                "add",
                "--no-checkout",
                "-B",
                &worktree_branch,
                &path_str,
                base_ref,
            ],
            WRITE_TIMEOUT,
            false,
        )
        .await?;

        let mut sparse_args = vec![
            "sparse-checkout".to_owned(),
            "set".to_owned(),
            "--cone".to_owned(),
            "--".to_owned(),
        ];
        sparse_args.extend(req.sparse_paths.iter().cloned());
        if let Err(err) = exec
            .run_checked(&worktree_path, &sparse_args, WRITE_TIMEOUT, false)
            .await
        {
            rollback_failed_create(exec, &repo.repo_root, &worktree_path, &worktree_branch).await;
            return Err(err);
        }

        if let Err(err) = exec
            .run_checked(
                &worktree_path,
                ["checkout", &worktree_branch],
                WRITE_TIMEOUT,
                false,
            )
            .await
        {
            rollback_failed_create(exec, &repo.repo_root, &worktree_path, &worktree_branch).await;
            return Err(err);
        }
    }

    resolver.invalidate_all();
    let canonical_wt = canonicalize_clean(&worktree_path).unwrap_or(worktree_path);
    Ok(CreatedWorktree {
        repo_root: repo.repo_root,
        worktree_path: canonical_wt,
        worktree_name: slug,
        worktree_branch,
        original_branch,
        original_head_commit,
        used_sparse_paths,
    })
}

async fn rollback_failed_create(
    exec: &GitExec,
    repo_root: &Path,
    worktree_path: &Path,
    branch: &str,
) {
    if let Some(p) = worktree_path.to_str() {
        let _ = exec
            .run(
                repo_root,
                ["worktree", "remove", "--force", p],
                WRITE_TIMEOUT,
                false,
            )
            .await;
    }
    let _ = exec
        .run(repo_root, ["branch", "-D", branch], READ_TIMEOUT, false)
        .await;
}

pub async fn inspect_worktree(
    exec: &GitExec,
    resolver: &RepoResolver,
    repo_root: &Path,
    worktree_path: &Path,
    base_ref: Option<&str>,
) -> Result<WorktreeDirtyCheck, GitError> {
    if !worktree_path.exists() || !worktree_path.is_dir() {
        return Ok(WorktreeDirtyCheck {
            changed_files: 0,
            commits: 0,
            verifiable: false,
        });
    }

    let status = exec
        .run(
            worktree_path,
            ["status", "--porcelain=v1"],
            READ_TIMEOUT,
            true,
        )
        .await?;
    if status.status_code != 0 {
        return Ok(WorktreeDirtyCheck {
            changed_files: 0,
            commits: 0,
            verifiable: false,
        });
    }
    let changed_files = u32::try_from(
        status
            .stdout
            .lines()
            .filter(|line| !line.trim().is_empty())
            .count(),
    )
    .unwrap_or(u32::MAX);

    let comparison_ref = if let Some(base) = base_ref.filter(|s| !s.trim().is_empty()) {
        Some(base.to_owned())
    } else if exec
        .run(
            worktree_path,
            ["rev-parse", "--verify", "-q", "@{upstream}"],
            READ_TIMEOUT,
            true,
        )
        .await
        .is_ok_and(|out| out.status_code == 0)
    {
        Some("@{upstream}".to_owned())
    } else if let Ok(Some(repo)) = resolver.resolve_repo(repo_root).await {
        repo.default_branch
    } else {
        None
    };

    let Some(base) = comparison_ref else {
        return Ok(WorktreeDirtyCheck {
            changed_files,
            commits: 0,
            verifiable: false,
        });
    };

    let range = format!("{base}..HEAD");
    let rev = exec
        .run(
            worktree_path,
            ["rev-list", "--count", &range],
            READ_TIMEOUT,
            true,
        )
        .await?;
    if rev.status_code != 0 {
        return Ok(WorktreeDirtyCheck {
            changed_files,
            commits: 0,
            verifiable: false,
        });
    }
    let Ok(commits) = rev.stdout.trim().parse::<u32>() else {
        return Ok(WorktreeDirtyCheck {
            changed_files,
            commits: 0,
            verifiable: false,
        });
    };

    Ok(WorktreeDirtyCheck {
        changed_files,
        commits,
        verifiable: true,
    })
}

pub async fn remove_worktree(
    exec: &GitExec,
    resolver: &RepoResolver,
    req: RemoveWorktreeRequest,
    lock_budget: Duration,
) -> Result<RemoveWorktreeOutcome, GitError> {
    let repo = resolver
        .resolve_repo(&req.repo_root)
        .await?
        .ok_or(GitError::NotARepository)?;
    if matches!(req.scope, RemoveWorktreeScope::Whitelist)
        && !is_whitelisted_worktree_path(&repo.repo_root, &req.worktree_path)
    {
        return Err(GitError::UnsafePath(
            "worktree path is not in allowed removal whitelist".to_owned(),
        ));
    }

    let canonical_target = if req.worktree_path.exists() {
        let canon = canonicalize_clean(&req.worktree_path)?;
        if canon == repo.repo_root {
            return Err(GitError::UnsafePath(
                "refusing to remove main repository root".to_owned(),
            ));
        }
        if matches!(req.scope, RemoveWorktreeScope::Whitelist)
            && !canon.starts_with(&repo.repo_root)
        {
            return Err(GitError::UnsafePath(
                "canonicalized worktree path escapes repository root".to_owned(),
            ));
        }
        canon
    } else {
        req.worktree_path.clone()
    };

    let _lease = GitWorktreeLease::acquire(&repo.common_dir, lock_budget).await?;

    let existing_wt = list_worktrees(exec, resolver, &repo.repo_root)
        .await?
        .into_iter()
        .find(|wt| wt.path == canonical_target && !wt.is_main);
    let wt_branch = existing_wt.as_ref().and_then(|wt| wt.branch.clone());

    let mut dirty_check = None;
    if canonical_target.exists() && matches!(req.mode, RemoveWorktreeMode::CleanOnly) {
        let check = inspect_worktree(
            exec,
            resolver,
            &repo.repo_root,
            &canonical_target,
            req.base_ref.as_deref(),
        )
        .await?;
        dirty_check = Some(check);
        if !check.verifiable {
            return Err(GitError::VerificationFailed(
                "unable to verify worktree clean state (fail-closed)".to_owned(),
            ));
        }
        if check.changed_files > 0 || check.commits > 0 {
            return Err(GitError::DirtyWorktree {
                changed_files: check.changed_files,
                commits: check.commits,
            });
        }
    }

    let path_str = canonical_target
        .to_str()
        .ok_or_else(|| GitError::UnsafePath("non-UTF8 worktree path".to_owned()))?
        .to_owned();

    let removed = if canonical_target.exists() {
        let args: &[&str] = match req.mode {
            RemoveWorktreeMode::CleanOnly => &["worktree", "remove", &path_str],
            RemoveWorktreeMode::Force => &["worktree", "remove", "--force", &path_str],
        };
        let out = exec
            .run(&repo.repo_root, args, WRITE_TIMEOUT, false)
            .await?;
        if out.status_code != 0 {
            if matches!(req.mode, RemoveWorktreeMode::Force) {
                let _ = tokio::fs::remove_dir_all(&canonical_target).await;
                let _ = exec
                    .run(&repo.repo_root, ["worktree", "prune"], READ_TIMEOUT, false)
                    .await;
                true
            } else {
                let msg = out
                    .stderr
                    .lines()
                    .next()
                    .unwrap_or("worktree remove failed");
                return Err(GitError::CommandFailed(msg.to_owned()));
            }
        } else {
            true
        }
    } else {
        let _ = exec
            .run(&repo.repo_root, ["worktree", "prune"], READ_TIMEOUT, false)
            .await;
        existing_wt.is_some()
    };

    let mut branch_deleted = false;
    if let Some(branch) = wt_branch
        && branch.starts_with("worktree-")
    {
        let flag = match req.mode {
            RemoveWorktreeMode::CleanOnly => "-d",
            RemoveWorktreeMode::Force => "-D",
        };
        if let Ok(out) = exec
            .run(
                &repo.repo_root,
                ["branch", flag, &branch],
                READ_TIMEOUT,
                false,
            )
            .await
            && out.status_code == 0
        {
            branch_deleted = true;
        }
    }

    resolver.invalidate_all();
    Ok(RemoveWorktreeOutcome {
        removed,
        dirty_check,
        branch_deleted,
    })
}

pub fn parse_pr_reference(input: &str) -> Option<u32> {
    let trimmed = input.trim();
    if let Some(digits) = trimmed.strip_prefix('#') {
        return parse_positive_u32(digits);
    }
    if trimmed.chars().all(|c| c.is_ascii_digit()) {
        return parse_positive_u32(trimmed);
    }
    for marker in ["/pull/", "/pulls/", "/merge_requests/"] {
        if let Some(pos) = trimmed.find(marker) {
            let after = &trimmed[pos + marker.len()..];
            let num_part: String = after.chars().take_while(|c| c.is_ascii_digit()).collect();
            if let Some(id) = parse_positive_u32(&num_part) {
                return Some(id);
            }
        }
    }
    None
}

fn parse_positive_u32(raw: &str) -> Option<u32> {
    if raw.is_empty() || !raw.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    raw.parse::<u32>().ok().filter(|n| *n > 0)
}
