//! Memory directory derivation for auto-experience.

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

/// Derive the auto-memory directory for a workspace directory.
pub fn derive_memory_dir(directory: &str) -> String {
    if let Some(override_dir) =
        crate::memory_auto_experience::env_access::var("CODEAGENT3_MEMORY_DIR_OVERRIDE")
    {
        return override_dir;
    }
    let base = crate::memory_auto_experience::env_access::var("CODEAGENT3_REMOTE_MEMORY_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| std::env::home_dir().unwrap_or_default().join(".cac"));
    let root = canonical_git_root(directory);
    base.join("projects")
        .join(sanitize_project(&root))
        .join("memory")
        .to_string_lossy()
        .into_owned()
}
