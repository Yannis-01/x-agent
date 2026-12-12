use crate::exec::{GitExec, READ_TIMEOUT, canonicalize_clean};
use git_contracts::{GitError, GitStatusSnapshot, RepoInfo};
use std::{
    collections::{HashMap, VecDeque},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

const MAX_CACHE_ENTRIES: usize = 50;

#[derive(Hash, Eq, PartialEq, Clone)]
struct StatusCacheKey {
    canonical_cwd: PathBuf,
    porcelain: bool,
}

struct CachedSnapshot {
    inserted_at: Instant,
    value: Option<GitStatusSnapshot>,
}

struct StatusCache {
    order: VecDeque<StatusCacheKey>,
    entries: HashMap<StatusCacheKey, CachedSnapshot>,
}

impl StatusCache {
    fn new() -> Self {
        Self {
            order: VecDeque::new(),
            entries: HashMap::new(),
        }
    }

    fn get(&mut self, key: &StatusCacheKey, ttl: Duration) -> Option<Option<GitStatusSnapshot>> {
        let expired = match self.entries.get(key) {
            Some(entry) => entry.inserted_at.elapsed() > ttl,
            None => return None,
        };
        if expired {
            self.entries.remove(key);
            self.order.retain(|item| item != key);
            return None;
        }
        self.order.retain(|item| item != key);
        self.order.push_back(key.clone());
        self.entries.get(key).map(|entry| entry.value.clone())
    }

    fn insert(&mut self, key: StatusCacheKey, value: Option<GitStatusSnapshot>) {
        if self.entries.contains_key(&key) {
            self.order.retain(|item| item != &key);
        } else if self.entries.len() >= MAX_CACHE_ENTRIES
            && let Some(evicted) = self.order.pop_front()
        {
            self.entries.remove(&evicted);
        }
        self.order.push_back(key.clone());
        self.entries.insert(
            key,
            CachedSnapshot {
                inserted_at: Instant::now(),
                value,
            },
        );
    }

    fn clear(&mut self) {
        self.order.clear();
        self.entries.clear();
    }
}

pub struct RepoResolver {
    exec: Arc<GitExec>,
    status_ttl: Duration,
    porcelain_ttl: Duration,
    cache: Mutex<StatusCache>,
}

impl RepoResolver {
    pub fn new(exec: Arc<GitExec>, status_ttl: Duration, porcelain_ttl: Duration) -> Self {
        Self {
            exec,
            status_ttl,
            porcelain_ttl,
            cache: Mutex::new(StatusCache::new()),
        }
    }

    pub fn invalidate_all(&self) {
        if let Ok(mut guard) = self.cache.lock() {
            guard.clear();
        }
    }

    pub async fn resolve_repo(&self, cwd: &Path) -> Result<Option<RepoInfo>, GitError> {
        if !cwd.exists() || !cwd.is_dir() {
            return Ok(None);
        }
        let clean_cwd = canonicalize_clean(cwd)?;

        // Four-step canonical resolution: toplevel, git-dir, git-common-dir, and HEAD/branch.
        let top_out = self
            .exec
            .run(
                &clean_cwd,
                ["rev-parse", "--show-toplevel"],
                READ_TIMEOUT,
                true,
            )
            .await?;
        if top_out.status_code != 0 {
            return Ok(None);
        }
        let raw_top = top_out.stdout.trim();
        if raw_top.is_empty() {
            return Ok(None);
        }
        let current_root = canonicalize_clean(Path::new(raw_top))?;

        let git_dir_raw = self
            .exec
            .run_checked(&clean_cwd, ["rev-parse", "--git-dir"], READ_TIMEOUT, true)
            .await?;
        let git_dir = resolve_relative_git_path(&clean_cwd, git_dir_raw.trim())?;

        let common_dir_raw = self
            .exec
            .run_checked(
                &clean_cwd,
                ["rev-parse", "--git-common-dir"],
                READ_TIMEOUT,
                true,
            )
            .await?;
        let common_dir = resolve_relative_git_path(&clean_cwd, common_dir_raw.trim())?;

        let repo_root = if common_dir
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n == ".git")
        {
            match common_dir.parent() {
                Some(parent) if parent.exists() => canonicalize_clean(parent)?,
                _ => current_root.clone(),
            }
        } else {
            current_root.clone()
        };

        let is_linked_worktree = current_root != repo_root || git_dir != common_dir;
        let current_branch = read_current_branch(&self.exec, &clean_cwd).await?;
        let head_commit = read_head_commit(&self.exec, &clean_cwd).await?;
        let default_branch = read_default_branch(&self.exec, &clean_cwd).await;
        let remote_url = read_remote_url(&self.exec, &clean_cwd).await;

        Ok(Some(RepoInfo {
            repo_root,
            git_dir,
            common_dir,
            current_root,
            current_branch,
            head_commit,
            default_branch,
            remote_url,
            is_linked_worktree,
        }))
    }

    pub async fn get_status(
        &self,
        cwd: &Path,
        porcelain: bool,
    ) -> Result<Option<GitStatusSnapshot>, GitError> {
        if !cwd.exists() || !cwd.is_dir() {
            return Ok(None);
        }
        let clean_cwd = canonicalize_clean(cwd)?;
        let key = StatusCacheKey {
            canonical_cwd: clean_cwd.clone(),
            porcelain,
        };
        let ttl = if porcelain {
            self.porcelain_ttl
        } else {
            self.status_ttl
        };
        if let Ok(mut guard) = self.cache.lock()
            && let Some(cached) = guard.get(&key, ttl)
        {
            return Ok(cached);
        }

        let Some(repo) = self.resolve_repo(&clean_cwd).await? else {
            if let Ok(mut guard) = self.cache.lock() {
                guard.insert(key, None);
            }
            return Ok(None);
        };

        let out = self
            .exec
            .run_checked(
                &clean_cwd,
                [
                    "status",
                    "--porcelain=v1",
                    "--branch",
                    "--untracked-files=all",
                    "--ignore-submodules=none",
                ],
                READ_TIMEOUT,
                true,
            )
            .await?;

        let mut untracked_count = 0u32;
        let mut staged_count = 0u32;
        let mut modified_count = 0u32;
        let mut ahead = 0u32;
        let mut behind = 0u32;
        let mut lines = Vec::new();

        for line in out.lines() {
            if let Some(header) = line.strip_prefix("## ") {
                parse_branch_tracking(header, &mut ahead, &mut behind);
                continue;
            }
            if line.is_empty() {
                continue;
            }
            if let Some(prefix) = line.get(0..2) {
                if prefix == "??" {
                    untracked_count = untracked_count.saturating_add(1);
                } else {
                    let bytes = prefix.as_bytes();
                    if bytes[0] != b' ' {
                        staged_count = staged_count.saturating_add(1);
                    }
                    if bytes[1] != b' ' {
                        modified_count = modified_count.saturating_add(1);
                    }
                }
            }
            if porcelain {
                lines.push(line.to_owned());
            }
        }

        let snapshot = Some(GitStatusSnapshot {
            branch: repo.current_branch,
            head_commit: repo.head_commit,
            dirty: untracked_count > 0 || staged_count > 0 || modified_count > 0,
            untracked_count,
            staged_count,
            modified_count,
            ahead,
            behind,
            porcelain_lines: lines,
        });

        if let Ok(mut guard) = self.cache.lock() {
            guard.insert(key, snapshot.clone());
        }
        Ok(snapshot)
    }
}

fn resolve_relative_git_path(cwd: &Path, raw: &str) -> Result<PathBuf, GitError> {
    let candidate = Path::new(raw);
    let joined = if candidate.is_absolute() {
        candidate.to_path_buf()
    } else {
        cwd.join(candidate)
    };
    if joined.exists() {
        canonicalize_clean(&joined)
    } else {
        Ok(joined)
    }
}

pub async fn read_current_branch(exec: &GitExec, cwd: &Path) -> Result<Option<String>, GitError> {
    let out = exec
        .run(
            cwd,
            ["symbolic-ref", "--short", "-q", "HEAD"],
            READ_TIMEOUT,
            true,
        )
        .await?;
    if out.status_code == 0 {
        let name = out.stdout.trim();
        if !name.is_empty() {
            return Ok(Some(name.to_owned()));
        }
    }
    Ok(None)
}

pub async fn read_head_commit(exec: &GitExec, cwd: &Path) -> Result<Option<String>, GitError> {
    let out = exec
        .run(
            cwd,
            ["rev-parse", "--verify", "-q", "HEAD"],
            READ_TIMEOUT,
            true,
        )
        .await?;
    if out.status_code == 0 {
        let commit = out.stdout.trim();
        if !commit.is_empty() {
            return Ok(Some(commit.to_owned()));
        }
    }
    Ok(None)
}

async fn read_default_branch(exec: &GitExec, cwd: &Path) -> Option<String> {
    if let Ok(out) = exec
        .run(
            cwd,
            ["symbolic-ref", "--short", "-q", "refs/remotes/origin/HEAD"],
            READ_TIMEOUT,
            true,
        )
        .await
        && out.status_code == 0
    {
        let raw = out.stdout.trim();
        let trimmed = raw.strip_prefix("origin/").unwrap_or(raw);
        if !trimmed.is_empty() {
            return Some(trimmed.to_owned());
        }
    }
    for candidate in ["main", "master"] {
        if let Ok(out) = exec
            .run(
                cwd,
                [
                    "show-ref",
                    "--verify",
                    "--quiet",
                    &format!("refs/heads/{candidate}"),
                ],
                READ_TIMEOUT,
                true,
            )
            .await
            && out.status_code == 0
        {
            return Some(candidate.to_owned());
        }
    }
    None
}

async fn read_remote_url(exec: &GitExec, cwd: &Path) -> Option<String> {
    let out = exec
        .run(
            cwd,
            ["config", "--get", "remote.origin.url"],
            READ_TIMEOUT,
            true,
        )
        .await
        .ok()?;
    if out.status_code == 0 {
        let url = out.stdout.trim();
        if !url.is_empty() {
            return Some(url.to_owned());
        }
    }
    None
}

fn parse_branch_tracking(header: &str, ahead: &mut u32, behind: &mut u32) {
    let Some(start) = header.rfind('[') else {
        return;
    };
    let Some(end) = header[start..].find(']') else {
        return;
    };
    let inner = &header[start + 1..start + end];
    for part in inner.split(',') {
        let part = part.trim();
        if let Some(val) = part.strip_prefix("ahead ") {
            if let Ok(n) = val.trim().parse::<u32>() {
                *ahead = n;
            }
        } else if let Some(val) = part.strip_prefix("behind ")
            && let Ok(n) = val.trim().parse::<u32>()
        {
            *behind = n;
        }
    }
}
