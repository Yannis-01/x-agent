//! Parse one Git invocation. --raw and --numstat use NUL-terminated paths;
//! patches follow in the same order. Never infer a path by splitting a header
//! on whitespace or by trying to undo Git's C-style quoting.
use super::{MAX_FILE_BYTES, MAX_FILES};
use git_contracts::{GitDiffFormat, GitDiffHunk, GitError, GitFileDiff, GitFileStatus};
use std::path::{Component, PathBuf};

pub(super) fn invalid_diff() -> GitError {
    GitError::CommandFailed("invalid working tree diff output".into())
}

pub(super) fn path(raw: &[u8]) -> Result<PathBuf, GitError> {
    #[cfg(unix)]
    let path = {
        use std::{ffi::OsStr, os::unix::ffi::OsStrExt};
        PathBuf::from(OsStr::from_bytes(raw))
    };
    #[cfg(not(unix))]
    let path = PathBuf::from(std::str::from_utf8(raw).map_err(|_| invalid_diff())?);
    if path.as_os_str().is_empty()
        || path
            .components()
            .any(|c| !matches!(c, Component::Normal(_)))
    {
        return Err(GitError::UnsafePath(
            "invalid path in working tree diff".into(),
        ));
    }
    Ok(path)
}

pub(super) fn empty_file(path: PathBuf, status: GitFileStatus) -> GitFileDiff {
    GitFileDiff {
        path,
        old_path: None,
        status,
        additions: 0,
        deletions: 0,
        patch: None,
        hunks: vec![],
        is_binary: false,
        is_large_file: false,
        is_truncated: false,
    }
}

fn field<'a>(input: &mut &'a [u8]) -> Result<&'a [u8], GitError> {
    let end = input
        .iter()
        .position(|&b| b == 0)
        .ok_or_else(invalid_diff)?;
    let value = &input[..end];
    *input = &input[end + 1..];
    Ok(value)
}

pub(super) fn files(
    mut input: &[u8],
    format: GitDiffFormat,
    lines_left: &mut usize,
) -> Result<Vec<GitFileDiff>, GitError> {
    let mut files = Vec::new();
    let mut sections = Vec::new();
    while input.starts_with(b":") {
        if files.len() >= MAX_FILES {
            return Err(GitError::DiffLimitExceeded);
        }
        let raw = field(&mut input)?;
        let kind = raw
            .rsplit(|&b| b == b' ')
            .next()
            .and_then(|s| s.first())
            .ok_or_else(invalid_diff)?;
        let status = match kind {
            b'A' => GitFileStatus::Added,
            b'D' => GitFileStatus::Deleted,
            b'R' => GitFileStatus::Renamed,
            b'M' | b'T' | b'U' => GitFileStatus::Modified,
            _ => return Err(invalid_diff()),
        };
        let old_path = if status == GitFileStatus::Renamed {
            Some(path(field(&mut input)?)?)
        } else {
            None
        };
        let mut file = empty_file(path(field(&mut input)?)?, status);
        file.old_path = old_path;
        files.push(file);
        // A type change is one raw record, but Git emits delete + add patches.
        sections.push(if *kind == b'T' { 2 } else { 1 });
    }

    for file in &mut files {
        let mut stats = field(&mut input)?.splitn(3, |&b| b == b'\t');
        let added = stats.next().ok_or_else(invalid_diff)?;
        let deleted = stats.next().ok_or_else(invalid_diff)?;
        let mut name = stats.next().ok_or_else(invalid_diff)?;
        if name.is_empty() {
            // Renames are followed by two NUL-terminated path fields.
            let old = field(&mut input)?;
            if let Some(previous) = &file.old_path
                && &path(old)? != previous
            {
                return Err(invalid_diff());
            }
            name = field(&mut input)?;
        }
        if path(name)? != file.path {
            return Err(invalid_diff());
        }
        if added == b"-" && deleted == b"-" {
            file.is_binary = true;
        } else {
            let count = |s: &[u8]| {
                std::str::from_utf8(s)
                    .ok()
                    .and_then(|n| n.parse().ok())
                    .ok_or_else(invalid_diff)
            };
            file.additions = count(added)?;
            file.deletions = count(deleted)?;
        }
    }

    if format != GitDiffFormat::Stats && !files.is_empty() {
        input = input.strip_prefix(b"\0").ok_or_else(invalid_diff)?;
        for (file, count) in files.iter_mut().zip(sections) {
            let start = input;
            for _ in 0..count {
                input = next_patch(input)?;
            }
            let patch = &start[..start.len() - input.len()];
            if file.is_binary {
                continue;
            }
            if patch.len() as u64 > MAX_FILE_BYTES {
                file.is_large_file = true;
                file.is_truncated = true;
                continue;
            }
            let text = String::from_utf8_lossy(patch);
            match format {
                GitDiffFormat::Patch => file.patch = Some(text.into_owned()),
                GitDiffFormat::Hunks => file.hunks = hunks(&text, lines_left)?,
                GitDiffFormat::Stats => unreachable!(),
            }
        }
    }
    if !input.is_empty() {
        return Err(invalid_diff());
    }
    Ok(files)
}

fn next_patch(input: &[u8]) -> Result<&[u8], GitError> {
    let mut rest = input
        .strip_prefix(b"diff --git ")
        .ok_or_else(invalid_diff)?;
    while let Some(i) = rest.iter().position(|&b| b == b'\n') {
        rest = &rest[i + 1..];
        if rest.starts_with(b"diff --git ") {
            return Ok(rest);
        }
    }
    Ok(&[])
}

fn range(value: Option<&str>, sign: char) -> Result<(u64, u64), GitError> {
    let range = value
        .and_then(|v| v.strip_prefix(sign))
        .ok_or_else(invalid_diff)?;
    let (start, lines) = range.split_once(',').unwrap_or((range, "1"));
    Ok((
        start.parse().map_err(|_| invalid_diff())?,
        lines.parse().map_err(|_| invalid_diff())?,
    ))
}

fn hunks(patch: &str, lines_left: &mut usize) -> Result<Vec<GitDiffHunk>, GitError> {
    let mut result: Vec<GitDiffHunk> = Vec::new();
    let mut in_hunk = false;
    for line in patch.split_terminator('\n') {
        if line.starts_with("diff --git ") {
            in_hunk = false;
        } else if let Some(header) = line.strip_prefix("@@ ") {
            let mut parts = header.split_ascii_whitespace();
            let (old_start, old_lines) = range(parts.next(), '-')?;
            let (new_start, new_lines) = range(parts.next(), '+')?;
            result.push(GitDiffHunk {
                old_start,
                old_lines,
                new_start,
                new_lines,
                lines: vec![],
            });
            in_hunk = true;
        } else if in_hunk {
            *lines_left = lines_left
                .checked_sub(1)
                .ok_or(GitError::DiffLimitExceeded)?;
            result
                .last_mut()
                .ok_or_else(invalid_diff)?
                .lines
                .push(line.to_owned());
        }
    }
    Ok(result)
}
