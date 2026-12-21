//! Memory directory resolution for auto-workspace.

use std::path::{Path, PathBuf};

fn canonical_git_root(directory: &str) -> PathBuf {
    let start = PathBuf::from(directory);
    for ancestor in start.ancestors() {
        if ancestor.join(".git").exists() {
            return ancestor.to_path_buf();
        }
    }
    start
}

fn sanitize_project(path: &Path) -> String {
    let mut sanitized: String = path
        .to_string_lossy()
        .bytes()
        .map(|byte| {
            if byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-') {
                char::from(byte)
            } else {
                '-'
            }
        })
        .collect();
    if sanitized.is_empty() {
        sanitized.push('-');
    }
    sanitized
}

fn expand_tilde(value: &str) -> String {
    if let Some(rest) = value
        .strip_prefix("~/")
        .or_else(|| value.strip_prefix("~\\"))
    {
        let home = std::env::home_dir().unwrap_or_default();
        return home.join(rest).to_string_lossy().into_owned();
    }
    value.to_owned()
}

/// Resolve the memory base directory (`REMOTE_MEMORY_DIR` or `~/.cac`).
pub fn memory_base() -> PathBuf {
    if let Some(remote) =
        crate::memory_auto_workspace::env_access::var("CODEAGENT3_REMOTE_MEMORY_DIR")
    {
        return PathBuf::from(remote);
    }
    std::env::home_dir().unwrap_or_default().join(".cac")
}

/// Resolve the auto-memory directory for a workspace directory.
pub fn resolve_memory_dir(directory: &str, settings_override: Option<&str>) -> String {
    if let Some(override_dir) =
        crate::memory_auto_workspace::env_access::var("CODEAGENT3_MEMORY_DIR_OVERRIDE")
    {
        return override_dir;
    }
    if let Some(override_dir) = settings_override
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        return expand_tilde(override_dir);
    }
    let root = canonical_git_root(directory);
    memory_base()
        .join("projects")
        .join(sanitize_project(&root))
        .join("memory")
        .to_string_lossy()
        .into_owned()
}
