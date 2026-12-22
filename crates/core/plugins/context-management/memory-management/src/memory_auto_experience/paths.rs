//! Memory directory derivation for auto-experience.

use std::path::{Path, PathBuf};

use context_management_contracts::memory::MemoryWorkspaceService;

use crate::memory_auto_experience::env_access;
use crate::memory_workspace::{canonical_git_root, expand_tilde, sanitize_path};

fn home_dir() -> PathBuf {
    std::env::home_dir().unwrap_or_default()
}

fn memory_base() -> PathBuf {
    if let Some(remote) = env_access::var("CODEAGENT3_REMOTE_MEMORY_DIR") {
        return PathBuf::from(remote);
    }
    home_dir().join(".cac")
}

/// Derive the auto-memory directory using the same precedence as workspace memory:
/// env override, settings `autoMemoryDirectory`, remote/default base, project slug.
pub fn derive_memory_dir_with_settings(directory: &str, settings_override: Option<&str>) -> String {
    if let Some(override_dir) = env_access::var("CODEAGENT3_MEMORY_DIR_OVERRIDE") {
        return override_dir;
    }
    if let Some(settings_dir) = settings_override
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        return expand_tilde(settings_dir, &home_dir())
            .to_string_lossy()
            .into_owned();
    }
    let root = canonical_git_root(Path::new(directory));
    memory_base()
        .join("projects")
        .join(sanitize_path(&root))
        .join("memory")
        .to_string_lossy()
        .into_owned()
}

/// Derive the auto-memory directory for a workspace directory.
pub fn derive_memory_dir(directory: &str) -> String {
    derive_memory_dir_with_settings(directory, None)
}

/// Resolve the extraction directory, preferring the workspace service and
/// falling back to the shared resolution rules when it is unavailable.
pub fn resolve_memory_dir(
    workspace: Option<&MemoryWorkspaceService>,
    directory: &str,
    settings_override: Option<&str>,
) -> String {
    if let Some(workspace) = workspace
        && let Ok(resolved) = workspace.resolve_memory_dir(directory)
    {
        return resolved;
    }
    derive_memory_dir_with_settings(directory, settings_override)
}

#[cfg(test)]
#[path = "../../tests/unit/memory_auto_experience/paths/tests.rs"]
mod tests;
