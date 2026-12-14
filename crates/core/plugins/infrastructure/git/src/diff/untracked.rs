//! An untracked file has a known empty base. Derive all forms from the same
//! checked file handle instead of asking a child process to reopen its path.
use super::{MAX_FILE_BYTES, open, parse};
use git_contracts::{GitDiffFormat, GitDiffHunk, GitError, GitFileDiff, GitFileStatus};
use std::{
    fmt::Write,
    io::{self, Read},
    path::{Path, PathBuf},
};

enum Content {
    Indirect,
    Large,
    TextOrBinary(Vec<u8>, &'static str),
}

fn read(root: &Path, path: &Path) -> io::Result<Content> {
    let Some(file) = open::regular(root, path)? else {
        return Ok(Content::Indirect);
    };
    let meta = file.metadata()?;
    if meta.len() > MAX_FILE_BYTES {
        return Ok(Content::Large);
    }
    #[cfg(unix)]
    let executable = {
        use std::os::unix::fs::MetadataExt;
        meta.mode() & 0o100 != 0
    };
    #[cfg(not(unix))]
    let executable = false;
    let mode = if executable { "100755" } else { "100644" };
    let mut bytes = Vec::new();
    file.take(MAX_FILE_BYTES + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_FILE_BYTES {
        return Ok(Content::Large);
    }
    Ok(Content::TextOrBinary(bytes, mode))
}

pub(super) async fn compare(
    root: &Path,
    path: PathBuf,
    format: GitDiffFormat,
    bytes_left: &mut usize,
    lines_left: &mut usize,
) -> Result<GitFileDiff, GitError> {
    let mut file = parse::empty_file(path.clone(), GitFileStatus::Untracked);
    let root = root.to_owned();
    let content = tokio::task::spawn_blocking(move || read(&root, &path))
        .await
        .map_err(|err| GitError::Io(err.to_string()))?
        .map_err(|err| GitError::Io(err.to_string()))?;
    let Content::TextOrBinary(bytes, mode) = content else {
        file.is_truncated = true;
        file.is_large_file = matches!(content, Content::Large);
        return Ok(file);
    };
    *bytes_left = bytes_left
        .checked_sub(bytes.len())
        .ok_or(GitError::DiffLimitExceeded)?;
    let Some(text) = std::str::from_utf8(&bytes)
        .ok()
        .filter(|s| !s.contains('\0'))
    else {
        file.is_binary = true;
        return Ok(file);
    };
    file.additions = text.split_terminator('\n').count() as u64;
    if format == GitDiffFormat::Stats {
        return Ok(file);
    }
    let eof = !text.is_empty() && !text.ends_with('\n');
    let count = file.additions as usize + usize::from(eof);
    if format == GitDiffFormat::Patch && (bytes.len() + count) as u64 > MAX_FILE_BYTES {
        file.is_large_file = true;
        file.is_truncated = true;
        return Ok(file);
    }
    if format == GitDiffFormat::Hunks {
        if count == 0 {
            return Ok(file);
        }
        *lines_left = lines_left
            .checked_sub(count)
            .ok_or(GitError::DiffLimitExceeded)?;
    }
    let lines = text
        .split_terminator('\n')
        .map(|line| format!("+{line}"))
        .chain(eof.then(|| "\\ No newline at end of file".to_owned()));
    if format == GitDiffFormat::Hunks {
        file.hunks.push(GitDiffHunk {
            old_start: 0,
            old_lines: 0,
            new_start: 1,
            new_lines: file.additions,
            lines: lines.collect(),
        });
    } else {
        let old = quoted_path("a", &file.path);
        let new = quoted_path("b", &file.path);
        let mut patch = format!("diff --git {old} {new}\nnew file mode {mode}\n");
        if file.additions > 0 {
            let range = if file.additions == 1 {
                "1".to_owned()
            } else {
                format!("1,{}", file.additions)
            };
            let _ = writeln!(patch, "--- /dev/null\n+++ {new}\n@@ -0,0 +{range} @@");
            for line in lines {
                patch.push_str(&line);
                patch.push('\n');
            }
        }
        if patch.len() as u64 > MAX_FILE_BYTES {
            file.is_large_file = true;
            file.is_truncated = true;
        } else {
            *bytes_left = bytes_left
                .checked_sub(patch.len().saturating_sub(bytes.len()))
                .ok_or(GitError::DiffLimitExceeded)?;
            file.patch = Some(patch);
        }
    }
    Ok(file)
}

// Git paths are already slash-delimited. Quote unsafe header bytes using the
// octal syntax supported by git apply, preserving normal Unicode names.
fn quoted_path(prefix: &str, path: &Path) -> String {
    if let Some(name) = path.to_str()
        && !name
            .chars()
            .any(|c| c.is_control() || matches!(c, '\\' | '"'))
    {
        return format!("{prefix}/{name}");
    }
    let mut quoted = format!("\"{prefix}/");
    for &byte in path.as_os_str().as_encoded_bytes() {
        if byte.is_ascii_graphic() && !matches!(byte, b'\\' | b'"') {
            quoted.push(byte as char);
        } else {
            let _ = write!(quoted, "\\{byte:03o}");
        }
    }
    quoted.push('"');
    quoted
}
