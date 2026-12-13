//! Read-only comparisons of a checkout's current contents against its own HEAD.
mod checkout;
mod open;
mod parse;
mod untracked;

use crate::{
    exec::{GitExec, READ_TIMEOUT},
    repo::RepoResolver,
};
use git_contracts::{
    GitDiffFormat, GitDiffRequest, GitDiffResult, GitError, GitFileDiff, GitFileStatus,
};
use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};
use tokio::{fs, io::AsyncReadExt, process::Command, time::timeout};

const MAX_FILES: usize = 512;
const MAX_FILE_BYTES: u64 = 1024 * 1024;
const MAX_OUTPUT_BYTES: usize = 8 * 1024 * 1024;
const MAX_HUNK_LINES: usize = 128 * 1024;
const EXCLUDE_WORKTREES: &str = ":(top,exclude).codeagent/worktrees";

pub(super) async fn get_working_tree_diff(
    exec: &GitExec,
    resolver: &RepoResolver,
    request: GitDiffRequest,
) -> Result<GitDiffResult, GitError> {
    // Include discovery and all untracked files in the same deadline.
    timeout(Duration::from_secs(30), async {
        let repo = checkout::resolve(resolver, &request.cwd).await?;
        let mut reader = DiffReader {
            exec,
            root: &repo.current_root,
            format: request.format,
            context: request.context_lines,
            bytes_left: MAX_OUTPUT_BYTES,
            lines_left: MAX_HUNK_LINES,
            filter_overrides: BTreeSet::new(),
        };
        reader.disable_filters().await?;
        // The empty tree is known to Git even in a new repository. Hash it
        // without -w so this works with SHA-1 and SHA-256 without writing.
        let base = match repo.head_commit {
            Some(head) => head,
            None => exec
                .run_checked(
                    reader.root,
                    ["hash-object", "-t", "tree", "--stdin"],
                    READ_TIMEOUT,
                    true,
                )
                .await?
                .trim()
                .to_owned(),
        };
        let mut files = reader.tracked(&base, None).await?;
        reader.append_untracked(&mut files, &base).await?;
        files.sort_unstable_by(|a, b| a.path.cmp(&b.path));
        Ok(GitDiffResult {
            current_root: repo.current_root,
            is_truncated: files.iter().any(|f| f.is_truncated),
            files,
        })
    })
    .await
    .map_err(|_| GitError::CommandTimeout)?
}

struct DiffReader<'a> {
    exec: &'a GitExec,
    root: &'a Path,
    format: GitDiffFormat,
    context: u32,
    bytes_left: usize,
    lines_left: usize,
    filter_overrides: BTreeSet<String>,
}

impl DiffReader<'_> {
    // --no-ext-diff and --no-textconv do not prevent Git from invoking
    // clean/process filters while comparing worktree files with blobs.
    async fn disable_filters(&mut self) -> Result<(), GitError> {
        let mut cmd = self.command()?;
        cmd.args([
            "config",
            "-z",
            "--name-only",
            "--get-regexp",
            r"^filter\..*\.(clean|smudge|process|required)$",
        ]);
        // --get-regexp exits with status 1 when there are no matching keys.
        let keys = self.output(cmd, true).await?;
        if keys.len() > 8192 {
            return Err(GitError::DiffLimitExceeded);
        }
        for key in keys.split(|b| *b == 0).filter(|k| !k.is_empty()) {
            let key = std::str::from_utf8(key).map_err(|_| parse::invalid_diff())?;
            if key.contains(['=', '\n', '\r']) {
                return Err(parse::invalid_diff());
            }
            let value = if key.ends_with(".required") {
                "false"
            } else {
                ""
            };
            self.filter_overrides.insert(format!("{key}={value}"));
        }
        Ok(())
    }

    fn command(&self) -> Result<Command, GitError> {
        let mut cmd = self.exec.command(self.root)?;
        cmd.stderr(Stdio::null())
            .env("GIT_OPTIONAL_LOCKS", "0")
            .env("GIT_NO_LAZY_FETCH", "1")
            .env_remove("GIT_EXTERNAL_DIFF")
            .env_remove("GIT_DIFF_OPTS")
            .env_remove("GIT_LITERAL_PATHSPECS")
            .env_remove("GIT_GLOB_PATHSPECS")
            .env_remove("GIT_NOGLOB_PATHSPECS")
            .args([
                "--no-pager",
                "-c",
                "core.hooksPath=/dev/null",
                "-c",
                "core.bigFileThreshold=8m",
                "-c",
                "core.fsmonitor=false",
                "-c",
                "core.quotePath=false",
                "-c",
                "diff.suppressBlankEmpty=false",
                "-c",
                "diff.interHunkContext=0",
            ]);
        for setting in &self.filter_overrides {
            cmd.arg("-c").arg(setting);
        }
        Ok(cmd)
    }

    fn diff_command(&self) -> Result<Command, GitError> {
        let mut cmd = self.command()?;
        cmd.args([
            "diff",
            "--find-renames",
            "-l512",
            "--ignore-submodules=dirty",
            "--submodule=short",
            "--raw",
            "--numstat",
            "-z",
            "--no-color",
            "--no-relative",
            "--no-ext-diff",
            "--no-textconv",
            "--src-prefix=a/",
            "--dst-prefix=b/",
        ]);
        if self.format != GitDiffFormat::Stats {
            if self.context > i32::MAX as u32 {
                return Err(GitError::DiffLimitExceeded);
            }
            cmd.arg(format!("--unified={}", self.context));
        }
        Ok(cmd)
    }

    // Bound the pipe while the child is running. Command::output() would first
    // accumulate arbitrary file contents in memory, including on error.
    async fn output(&mut self, mut cmd: Command, allow_one: bool) -> Result<Vec<u8>, GitError> {
        let read = async {
            let io_error = |e: std::io::Error| GitError::Io(e.to_string());
            let mut child = cmd.spawn().map_err(io_error)?;
            let mut bytes = Vec::new();
            child
                .stdout
                .take()
                .ok_or_else(|| GitError::Io("working tree diff pipe unavailable".into()))?
                .take(self.bytes_left as u64 + 1)
                .read_to_end(&mut bytes)
                .await
                .map_err(io_error)?;
            if bytes.len() > self.bytes_left {
                // GitExec enables kill_on_drop, including on timeouts.
                return Err(GitError::DiffLimitExceeded);
            }
            self.bytes_left -= bytes.len();
            let status = child.wait().await.map_err(io_error)?;
            if !(status.success() || allow_one && status.code() == Some(1)) {
                return Err(GitError::CommandFailed(
                    "could not read working tree changes".into(),
                ));
            }
            Ok(bytes)
        };
        timeout(READ_TIMEOUT, read)
            .await
            .map_err(|_| GitError::CommandTimeout)?
    }

    async fn tracked(
        &mut self,
        base: &str,
        restored: Option<(&Path, &[PathBuf])>,
    ) -> Result<Vec<GitFileDiff>, GitError> {
        let mut cmd = self.diff_command()?;
        if let Some((index, paths)) = restored {
            cmd.env("GIT_INDEX_FILE", index)
                .env("GIT_LITERAL_PATHSPECS", "1")
                .args([base, "--"])
                .args(paths);
        } else {
            cmd.args([base, "--", EXCLUDE_WORKTREES]);
        }
        let bytes = self.output(cmd, false).await?;
        let mut files = parse::files(&bytes, self.format, &mut self.lines_left)?;
        self.mark_large_deletions(base, &mut files).await?;
        for file in &mut files {
            if file.status == GitFileStatus::Deleted {
                continue;
            }
            let absolute = self.root.join(&file.path);
            let Ok(meta) = fs::symlink_metadata(&absolute).await else {
                continue;
            };
            // Tracked symlinks use Git's link blob, not the target contents.
            // A regular file behind a junction or hard link must not leak its contents.
            if meta.is_file() && !is_direct_file(self.root, &file.path).await? {
                return Err(GitError::UnsafePath("indirect working tree path".into()));
            }
            if meta.len() > MAX_FILE_BYTES {
                file.is_large_file = true;
                file.is_truncated = true;
                file.patch = None;
                file.hunks.clear();
            }
        }
        Ok(files)
    }

    // A deleted file has no filesystem metadata. Limit tree lookup to those
    // exact paths, in bounded batches, without reading the old blob contents.
    async fn mark_large_deletions(
        &mut self,
        base: &str,
        files: &mut [GitFileDiff],
    ) -> Result<(), GitError> {
        let mut deleted: Vec<_> = files
            .iter()
            .filter(|file| file.status == GitFileStatus::Deleted)
            .map(|file| file.path.clone())
            .collect();
        while !deleted.is_empty() {
            let mut cmd = self.command()?;
            cmd.env("GIT_LITERAL_PATHSPECS", "1")
                .args(["ls-tree", "--long", "-z", base, "--"]);
            let mut len = 0;
            while let Some(path) = deleted.last() {
                len += path.as_os_str().len() + 1;
                if len > 8192 {
                    if path.as_os_str().len() >= 8192 {
                        return Err(GitError::DiffLimitExceeded);
                    }
                    break;
                }
                cmd.arg(path);
                deleted.pop();
            }
            let data = self.output(cmd, false).await?;
            for entry in data.split(|b| *b == 0).filter(|s| !s.is_empty()) {
                let tab = entry
                    .iter()
                    .position(|&b| b == b'\t')
                    .ok_or_else(parse::invalid_diff)?;
                let size = std::str::from_utf8(&entry[..tab])
                    .ok()
                    .and_then(|header| header.split_ascii_whitespace().next_back())
                    .ok_or_else(parse::invalid_diff)?;
                if size == "-"
                    || size.parse::<u64>().map_err(|_| parse::invalid_diff())? <= MAX_FILE_BYTES
                {
                    continue;
                }
                let path = parse::path(&entry[tab + 1..])?;
                let file = files
                    .iter_mut()
                    .find(|f| f.path == path)
                    .ok_or_else(parse::invalid_diff)?;
                file.is_large_file = true;
                file.is_truncated = true;
                file.patch = None;
                file.hunks.clear();
            }
        }
        Ok(())
    }

    async fn append_untracked(
        &mut self,
        files: &mut Vec<GitFileDiff>,
        base: &str,
    ) -> Result<(), GitError> {
        let mut cmd = self.command()?;
        cmd.args([
            "ls-files",
            "--others",
            "--exclude-standard",
            "-z",
            "--",
            EXCLUDE_WORKTREES,
        ]);
        let paths = self.output(cmd, false).await?;
        // Nested repositories are reported as directory names with a trailing slash.
        let names = paths
            .split(|b| *b == 0)
            .filter(|n| !n.is_empty() && !n.ends_with(b"/"));
        if names.clone().count() > MAX_FILES {
            return Err(GitError::DiffLimitExceeded);
        }
        let mut restored = vec![];
        for name in names {
            let path = parse::path(name)?;
            if let Some(file) = files.iter_mut().find(|file| file.path == path) {
                if file.status != GitFileStatus::Deleted {
                    return Err(parse::invalid_diff());
                }
                if is_direct_file(self.root, &path).await? {
                    restored.push(path);
                } else {
                    *file = parse::empty_file(path, GitFileStatus::Modified);
                    file.is_truncated = true;
                }
                continue;
            }
            if files.len() >= MAX_FILES {
                return Err(GitError::DiffLimitExceeded);
            }
            files.push(
                untracked::compare(
                    self.root,
                    path,
                    self.format,
                    &mut self.bytes_left,
                    &mut self.lines_left,
                )
                .await?,
            );
        }
        if !restored.is_empty() {
            self.compare_restored(files, base, &restored).await?;
        }
        Ok(())
    }

    // A staged deletion followed by recreation is both deleted and untracked
    // in the real index. Compare just those paths using a private HEAD index
    // to report one net modification, or none if the content was restored.
    async fn compare_restored(
        &mut self,
        files: &mut Vec<GitFileDiff>,
        base: &str,
        restored: &[PathBuf],
    ) -> Result<(), GitError> {
        if restored.iter().map(|p| p.as_os_str().len()).sum::<usize>() > 8192 {
            return Err(GitError::DiffLimitExceeded);
        }
        let mut builder = tempfile::Builder::new();
        builder.prefix("git-diff-");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            builder.permissions(std::fs::Permissions::from_mode(0o700));
        }
        let temp = builder
            .tempdir()
            .map_err(|err| GitError::Io(err.to_string()))?;
        let index = temp.path().join("index");
        let mut cmd = self.command()?;
        cmd.env("GIT_INDEX_FILE", &index).args([
            "-c",
            "core.splitIndex=false",
            "-c",
            "core.sparseCheckout=false",
            "read-tree",
            base,
        ]);
        self.output(cmd, false).await?;
        let changes = self.tracked(base, Some((&index, restored))).await?;
        files.retain(|file| !restored.contains(&file.path));
        files.extend(changes);
        Ok(())
    }
}

async fn is_direct_file(root: &Path, path: &Path) -> Result<bool, GitError> {
    let root = root.to_owned();
    let path = path.to_owned();
    tokio::task::spawn_blocking(move || open::regular(&root, &path).map(|file| file.is_some()))
        .await
        .map_err(|err| GitError::Io(err.to_string()))?
        .map_err(|err| GitError::Io(err.to_string()))
}
