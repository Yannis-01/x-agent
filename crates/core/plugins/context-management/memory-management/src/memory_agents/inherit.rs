//! Teammate memory inheritance helpers.

use std::path::PathBuf;

use crate::memory_agents::{
    config::MemoryAgentsConfig,
    path::{canonical_git_root, normalize_path, sanitize_path},
};

/// Environment variable forwarded to pane teammate spawns.
pub const TEAMMATE_INHERITED_ENV: &str = "CODEAGENT3_REMOTE_MEMORY_DIR";

/// Build inherited spawn environment pairs from the current environment.
///
/// In-process teammates naturally inherit the process environment; pane/tmux
/// spawn paths should merge these pairs into the child environment.
pub fn inherited_spawn_env() -> Vec<(String, String)> {
    let value = crate::memory_agents::env_access::var(TEAMMATE_INHERITED_ENV);
    inherited_spawn_env_with(value.as_deref())
}

/// Pure helper for spawn environment forwarding (usable in tests).
pub fn inherited_spawn_env_with(value: Option<&str>) -> Vec<(String, String)> {
    match value.map(str::trim).filter(|value| !value.is_empty()) {
        Some(value) => vec![(TEAMMATE_INHERITED_ENV.to_owned(), value.to_owned())],
        None => Vec::new(),
    }
}

/// Resolve the auto-memory directory keyed by canonical git root so worktrees share it.
pub fn resolve_auto_memory_dir(config: &MemoryAgentsConfig, directory: &str) -> PathBuf {
    let start = normalize_path(std::path::Path::new(directory));
    let root = canonical_git_root(&start);
    config
        .memory_base()
        .join("projects")
        .join(sanitize_path(&root))
        .join("memory")
}
