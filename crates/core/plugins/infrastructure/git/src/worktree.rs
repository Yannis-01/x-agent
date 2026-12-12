use crate::{
    exec::{GitExec, READ_TIMEOUT, WRITE_TIMEOUT, canonicalize_clean},
    repo::{RepoResolver, read_current_branch, read_head_commit},
};
use git_contracts::{
    CreateWorktreeRequest, CreatedWorktree, GitError, RemoveWorktreeMode, RemoveWorktreeOutcome,
    RemoveWorktreeRequest, RemoveWorktreeScope, RepoInfo, WorktreeDirtyCheck, WorktreeInfo,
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
    read_worktrees(exec, &repo.repo_root).await
}

async fn read_worktrees(exec: &GitExec, repo_root: &Path) -> Result<Vec<WorktreeInfo>, GitError> {
    let out = exec
        .run_checked(
            repo_root,
            ["worktree", "list", "--porcelain", "-z"],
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

    for line in out.split('\0') {
        if line.is_empty() {
            if let Some(path) = current_path.take() {
                // Preserve the registered path. Following a replacement symlink here
                // would attribute the registration to its new destination.
                let is_main = path == repo_root;
                result.push(WorktreeInfo {
                    path,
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
            current_path = Some(PathBuf::from(rest));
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

async fn available_worktree(
    exec: &GitExec,
    repo_root: &Path,
    registered: &[WorktreeInfo],
    req: &CreateWorktreeRequest,
) -> Result<(String, PathBuf, String), GitError> {
    // Bound the number of probes under the repository lease. Never prune a
    // missing checkout: it may just be offline or moved, with a valuable index.
    let attempts = if req.retry_on_conflict { 100 } else { 1 };
    for attempt in 1..=attempts {
        let slug = if attempt == 1 {
            req.worktree_name.clone()
        } else {
            retry_slug(&req.worktree_name, attempt)?
        };
        let path = worktree_path_for(repo_root, &slug)?;
        let branch = branch_name_for_slug(&slug);
        if registered
            .iter()
            .any(|wt| !wt.is_main && path != wt.path && path.starts_with(&wt.path))
        {
            return Err(GitError::UnsafePath(
                "cannot nest a checkout inside another worktree".into(),
            ));
        }
        if path.try_exists().map_err(|e| GitError::Io(e.to_string()))?
            || registered
                .iter()
                .any(|wt| wt.path == path || wt.branch.as_deref() == Some(branch.as_str()))
        {
            continue;
        }
        let reference = format!("refs/heads/{branch}");
        let probe = exec
            .run(
                repo_root,
                ["show-ref", "--verify", "--quiet", &reference],
                READ_TIMEOUT,
                true,
            )
            .await?;
        match probe.status_code {
            0 => continue,
            1 => return Ok((slug, path, branch)),
            _ => {
                return Err(GitError::VerificationFailed(
                    "cannot check branch availability".to_owned(),
                ));
            }
        }
    }
    Err(GitError::CommandFailed(
        "worktree path or branch already exists".to_owned(),
    ))
}

async fn prepare_parent(repo_root: &Path, path: &Path) -> Result<(), GitError> {
    let relative = path
        .parent()
        .and_then(|p| p.strip_prefix(repo_root).ok())
        .ok_or_else(|| GitError::UnsafePath("invalid worktree parent".to_owned()))?;
    let mut parent = repo_root.to_owned();
    let container = repo_root.join(".codeagent").join("worktrees");
    for component in relative.components() {
        parent.push(component);
        let created = match tokio::fs::create_dir(&parent).await {
            Ok(()) => true,
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => false,
            Err(err) => return Err(GitError::Io(err.to_string())),
        };
        if !parent.is_dir() || canonicalize_clean(&parent)? != parent {
            return Err(GitError::UnsafePath(
                "worktree parent is not a direct directory".to_owned(),
            ));
        }
        // Keep nested checkouts out of the main index. Never change a pre-existing
        // directory's ignore policy or overwrite a file created by another writer.
        if created && parent == container {
            use tokio::io::AsyncWriteExt;
            let mut ignore = tokio::fs::File::create_new(parent.join(".gitignore"))
                .await
                .map_err(|e| GitError::Io(e.to_string()))?;
            ignore
                .write_all(b"*\n")
                .await
                .map_err(|e| GitError::Io(e.to_string()))?;
            ignore
                .flush()
                .await
                .map_err(|e| GitError::Io(e.to_string()))?;
        }
    }
    if path.symlink_metadata().is_ok() {
        return Err(GitError::UnsafePath(
            "worktree path is already occupied".to_owned(),
        ));
    }
    Ok(())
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
    let base_commit = match req.base_branch.as_deref().map(str::trim) {
        None | Some("" | "HEAD") => original_head_commit.clone(),
        Some(base) => exec
            .run_checked(
                &repo.repo_root,
                [
                    "rev-parse",
                    "--verify",
                    "--end-of-options",
                    &format!("{base}^{{commit}}"),
                ],
                READ_TIMEOUT,
                true,
            )
            .await?
            .trim()
            .to_owned(),
    };

    let registered = read_worktrees(exec, &repo.repo_root).await?;
    let (slug, worktree_path, worktree_branch) =
        available_worktree(exec, &repo.repo_root, &registered, &req).await?;
    prepare_parent(&repo.repo_root, &worktree_path).await?;

    let path_str = worktree_path
        .to_str()
        .ok_or_else(|| GitError::UnsafePath("non-UTF8 worktree path".to_owned()))?
        .to_owned();

    let used_sparse_paths = !req.sparse_paths.is_empty();
    let mut add = vec!["worktree", "add"];
    if used_sparse_paths {
        add.push("--no-checkout");
    }
    // -b is the final guard if another Git client creates the branch after our probe.
    add.extend(["-b", &worktree_branch, "--", &path_str, &base_commit]);
    if let Err(error) = exec
        .run_checked(&repo.repo_root, add, WRITE_TIMEOUT, false)
        .await
    {
        // A post-checkout hook may fail after checkout. A failed add is not
        // proof of ownership: another Git process could also have won the race.
        resolver.invalidate_all();
        if worktree_path.symlink_metadata().is_ok() {
            return Err(GitError::CommandFailed(format!(
                "{error}; inspect the retained checkout for {worktree_branch}"
            )));
        }
        return Err(error);
    }
    if used_sparse_paths {
        let mut sparse_args = vec![
            "sparse-checkout".to_owned(),
            "set".to_owned(),
            "--cone".to_owned(),
            "--".to_owned(),
        ];
        sparse_args.extend(req.sparse_paths.iter().cloned());
        let sparse_result = async {
            exec.run_checked(&worktree_path, &sparse_args, WRITE_TIMEOUT, false)
                .await?;
            exec.run_checked(
                &worktree_path,
                ["checkout", &worktree_branch],
                WRITE_TIMEOUT,
                false,
            )
            .await
        }
        .await;
        if let Err(error) = sparse_result {
            let rollback = RemoveWorktreeRequest {
                repo_root: repo.repo_root.clone(),
                worktree_path,
                base_ref: Some(base_commit),
                mode: RemoveWorktreeMode::CleanOnly,
                scope: RemoveWorktreeScope::JustCreated,
            };
            let result = remove_under_lease(exec, resolver, &repo, &rollback, true).await;
            resolver.invalidate_all();
            return Err(match result {
                Ok(outcome) if outcome.branch_deleted => error,
                Ok(_) => {
                    GitError::CommandFailed(format!("{error}; retained branch {worktree_branch}"))
                }
                Err(reason) => GitError::CommandFailed(format!(
                    "{error}; rollback of {worktree_branch} failed: {reason}"
                )),
            });
        }
    }

    resolver.invalidate_all();
    let canonical_wt = canonicalize_clean(&worktree_path)?;
    if canonical_wt != worktree_path {
        return Err(GitError::UnsafePath(
            "worktree path changed during creation".into(),
        ));
    }
    let checkout = resolver
        .resolve_repo(&worktree_path)
        .await?
        .ok_or_else(|| GitError::UnsafePath("worktree missing after creation".into()))?;
    if checkout.current_root != worktree_path
        || checkout.common_dir != repo.common_dir
        || checkout.git_dir.parent() != Some(repo.common_dir.join("worktrees").as_path())
        || checkout.current_branch.as_deref() != Some(worktree_branch.as_str())
    {
        return Err(GitError::UnsafePath(
            "worktree changed during creation".into(),
        ));
    }
    Ok(CreatedWorktree {
        repo_root: repo.repo_root,
        worktree_path: canonical_wt,
        worktree_name: slug,
        worktree_branch,
        original_branch,
        original_head_commit,
        base_commit,
        used_sparse_paths,
    })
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
            [
                "status",
                "--porcelain=v1",
                "--untracked-files=all",
                "--ignored=matching",
                "--ignore-submodules=none",
            ],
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
            ["rev-list", "--count", "--end-of-options", &range, "--"],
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
    let _lease = GitWorktreeLease::acquire(&repo.common_dir, lock_budget).await?;
    remove_under_lease(exec, resolver, &repo, &req, false).await
}

// Immediately after --no-checkout Git reports all tracked files as deleted.
// Force is safe for this rollback only while there is no index or user file.
fn empty_uninitialized_checkout(checkout: &RepoInfo) -> bool {
    checkout
        .git_dir
        .join("index")
        .symlink_metadata()
        .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
        && checkout
            .current_root
            .join(".git")
            .symlink_metadata()
            .is_ok_and(|m| m.is_file())
        && std::fs::read_dir(&checkout.current_root).is_ok_and(|mut entries| {
            entries.all(|entry| entry.is_ok_and(|e| e.file_name() == ".git"))
        })
}

async fn remove_under_lease(
    exec: &GitExec,
    resolver: &RepoResolver,
    repo: &RepoInfo,
    req: &RemoveWorktreeRequest,
    sparse_rollback: bool,
) -> Result<RemoveWorktreeOutcome, GitError> {
    let target = canonicalize_clean(&req.worktree_path)?;
    if target == repo.repo_root
        || target != req.worktree_path
        || (matches!(req.scope, RemoveWorktreeScope::Whitelist)
            && !is_whitelisted_worktree_path(&repo.repo_root, &target))
    {
        return Err(GitError::UnsafePath(
            "invalid worktree removal path".to_owned(),
        ));
    }

    let worktrees = read_worktrees(exec, &repo.repo_root).await?;
    if worktrees
        .iter()
        .any(|wt| wt.path != target && wt.path.starts_with(&target))
    {
        return Err(GitError::UnsafePath(
            "another worktree is nested in this checkout".into(),
        ));
    }
    let registered = worktrees
        .into_iter()
        .find(|wt| wt.path == target && !wt.is_main && !wt.is_bare && !wt.prunable)
        .ok_or_else(|| GitError::UnsafePath("not a registered linked worktree".to_owned()))?;
    if registered.locked {
        return Err(GitError::UnsafePath(
            "refusing to remove a locked worktree".to_owned(),
        ));
    }
    // A directory can be replaced while a session is offline. Require agreement
    // between the registration and what Git resolves from the checkout itself.
    let checkout = resolver
        .resolve_repo(&target)
        .await?
        .ok_or_else(|| GitError::UnsafePath("worktree is no longer a repository".to_owned()))?;
    // A managed slug can span multiple directories. Round-trip the complete
    // branch suffix through the creation rule instead of comparing the basename.
    let managed = target.starts_with(repo.repo_root.join(".codeagent").join("worktrees"));
    let branch_matches_path = registered
        .branch
        .as_deref()
        .and_then(|branch| branch.strip_prefix("worktree-"))
        .is_some_and(|slug| {
            worktree_path_for(&repo.repo_root, slug).is_ok_and(|path| path == target)
        });
    if checkout.current_root != target
        || checkout.common_dir != repo.common_dir
        || checkout.git_dir.parent() != Some(repo.common_dir.join("worktrees").as_path())
        || checkout.current_branch != registered.branch
        || checkout.head_commit != registered.head_commit
        || (sparse_rollback && registered.head_commit != req.base_ref)
        || (managed && !branch_matches_path)
    {
        return Err(GitError::UnsafePath(
            "worktree registration or branch changed".to_owned(),
        ));
    }

    let empty_rollback = sparse_rollback && empty_uninitialized_checkout(&checkout);
    let dirty_check = if !empty_rollback && matches!(req.mode, RemoveWorktreeMode::CleanOnly) {
        let check = inspect_worktree(
            exec,
            resolver,
            &repo.repo_root,
            &target,
            req.base_ref.as_deref(),
        )
        .await?;
        if !check.verifiable {
            return Err(GitError::VerificationFailed(
                "unable to verify worktree clean state (fail-closed)".to_owned(),
            ));
        }
        if !check.is_clean() {
            return Err(GitError::DirtyWorktree {
                changed_files: check.changed_files,
                commits: check.commits,
            });
        }
        Some(check)
    } else {
        None
    };

    let path_str = target
        .to_str()
        .ok_or_else(|| GitError::UnsafePath("non-UTF8 worktree path".to_owned()))?;
    // Git performs a second status check on removal. Do not let user display
    // settings suppress untracked files there either. Git failures are final.
    let mut args = vec!["-c", "status.showUntrackedFiles=all", "worktree", "remove"];
    if empty_rollback || matches!(req.mode, RemoveWorktreeMode::Force) {
        args.push("--force");
    }
    args.extend(["--", path_str]);
    exec.run_checked(&repo.repo_root, args, WRITE_TIMEOUT, false)
        .await?;

    // A worktree can have a different user branch checked out. A name prefix
    // alone is not evidence that the branch belongs to this operation.
    let mut branch_deleted = false;
    if branch_matches_path
        && let Some(branch) = registered.branch
        && let Some(tip) = registered.head_commit
    {
        // Keep unmerged branches on normal exit. Unlike branch -D, update-ref
        // atomically rejects a ref that has moved since we inspected the checkout.
        let may_drop = sparse_rollback
            || req.mode == RemoveWorktreeMode::Force
            || exec
                .run_checked(
                    &repo.repo_root,
                    ["merge-base", "--is-ancestor", &tip, "HEAD"],
                    READ_TIMEOUT,
                    true,
                )
                .await
                .is_ok();
        if may_drop
            && read_worktrees(exec, &repo.repo_root)
                .await
                .is_ok_and(|trees| !trees.iter().any(|wt| wt.branch.as_ref() == Some(&branch)))
        {
            let reference = format!("refs/heads/{branch}");
            branch_deleted = exec
                .run_checked(
                    &repo.repo_root,
                    ["update-ref", "--no-deref", "-d", &reference, &tip],
                    WRITE_TIMEOUT,
                    false,
                )
                .await
                .is_ok();
        }
    }

    resolver.invalidate_all();
    Ok(RemoveWorktreeOutcome {
        removed: true,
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
