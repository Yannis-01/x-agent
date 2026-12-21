//! Agent memory path resolution and ownership helpers.

use std::{
    fs,
    path::{Component, Path, PathBuf},
};

use context_management_contracts::memory::{AgentMemoryScope, MemoryError};

use crate::memory_agents::config::MemoryAgentsConfig;

/// Lexically normalize a path without touching disk.
pub fn normalize_path(path: &Path) -> PathBuf {
    let mut parts: Vec<Component<'_>> = Vec::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => match parts.last() {
                Some(Component::Normal(_)) => {
                    parts.pop();
                }
                Some(Component::RootDir | Component::Prefix(_)) => {}
                _ => parts.push(component),
            },
            other => parts.push(other),
        }
    }
    let mut output = PathBuf::new();
    for part in parts {
        output.push(part.as_os_str());
    }
    if output.as_os_str().is_empty() {
        PathBuf::from(".")
    } else {
        output
    }
}

/// Sanitize an agent type into one safe path segment.
pub fn sanitize_agent_type_for_path(agent_type: &str) -> Result<String, MemoryError> {
    let trimmed = agent_type.trim();
    if trimmed.is_empty()
        || trimmed == "."
        || trimmed == ".."
        || trimmed
            .chars()
            .any(|character| matches!(character, '/' | '\\' | '\0'))
        || trimmed.contains("..")
    {
        return Err(MemoryError::PathForbidden(
            "invalid agent type for memory path".into(),
        ));
    }
    Ok(trimmed.replace(':', "-"))
}

/// Sanitize a path into one project directory segment.
pub fn sanitize_path(path: &Path) -> String {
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

fn strip_verbatim(mut path: PathBuf) -> PathBuf {
    #[cfg(windows)]
    {
        let text = path.to_string_lossy();
        if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
            path = PathBuf::from(format!(r"\\{rest}"));
        } else if let Some(rest) = text.strip_prefix(r"\\?\") {
            path = PathBuf::from(rest.to_owned());
        }
    }
    path
}

pub(crate) fn absolute_directory(path: &Path) -> PathBuf {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf())
    };
    fs::canonicalize(&absolute)
        .map(strip_verbatim)
        .unwrap_or_else(|_| normalize_path(&absolute))
}

pub(crate) fn path_key(path: &Path) -> String {
    let normalized = normalize_path(path);
    let mut raw = normalized.to_string_lossy().into_owned();
    #[cfg(windows)]
    {
        if let Some(rest) = raw.strip_prefix(r"\\?\UNC\") {
            raw = format!(r"\\{rest}");
        } else if let Some(rest) = raw.strip_prefix(r"\\?\") {
            raw = rest.to_owned();
        }
    }
    let text = raw.replace('\\', "/");
    let trimmed = text.trim_end_matches('/');
    if cfg!(windows) {
        trimmed.to_ascii_lowercase()
    } else {
        trimmed.to_owned()
    }
}

pub(crate) fn within(path: &Path, directory: &Path) -> bool {
    let key = path_key(path);
    let root = path_key(directory);
    !root.is_empty()
        && key.len() > root.len()
        && key.starts_with(&root)
        && key.as_bytes().get(root.len()) == Some(&b'/')
}

fn expand_gitdir(root: &Path, gitdir: &str) -> PathBuf {
    let path = PathBuf::from(gitdir);
    if path.is_absolute() {
        path
    } else {
        root.join(path)
    }
}

fn canonical_root_from_gitdir(gitdir: &Path) -> Option<PathBuf> {
    for ancestor in gitdir.ancestors() {
        if ancestor.file_name().and_then(|name| name.to_str()) == Some(".git") {
            return ancestor.parent().map(Path::to_path_buf);
        }
    }
    None
}

/// Resolve `(git_root, canonical_git_root)` for a directory.
pub(crate) fn git_roots(directory: &Path) -> (Option<PathBuf>, PathBuf) {
    let start = absolute_directory(directory);
    let fallback = start.clone();
    for ancestor in start.ancestors() {
        let dot_git = ancestor.join(".git");
        if dot_git.is_dir() {
            return (Some(ancestor.to_path_buf()), ancestor.to_path_buf());
        }
        if dot_git.is_file() {
            if let Ok(text) = fs::read_to_string(&dot_git)
                && let Some(gitdir) = text
                    .lines()
                    .find_map(|line| line.trim().strip_prefix("gitdir:"))
                    .map(str::trim)
            {
                let gitdir_path = expand_gitdir(ancestor, gitdir);
                let canonical = canonical_root_from_gitdir(&gitdir_path)
                    .unwrap_or_else(|| ancestor.to_path_buf());
                return (Some(ancestor.to_path_buf()), canonical);
            }
            return (Some(ancestor.to_path_buf()), ancestor.to_path_buf());
        }
    }
    (None, fallback)
}

/// Canonical git root falling back to the canonical directory.
pub fn canonical_git_root(directory: &Path) -> PathBuf {
    git_roots(directory).1
}

/// First project config directory for a request directory.
pub(crate) fn project_config_dir(directory: &str) -> PathBuf {
    let start = absolute_directory(Path::new(directory));
    if start.file_name().and_then(|name| name.to_str()) == Some(".cac") {
        return start;
    }
    for ancestor in start.ancestors() {
        let candidate = ancestor.join(".cac");
        if candidate.is_dir() {
            return candidate;
        }
    }
    let root = git_roots(&start).0.unwrap_or(start);
    root.join(".cac")
}

/// Resolve agent memory directory for scope and request directory.
pub(crate) fn resolve_memory_dir(
    config: &MemoryAgentsConfig,
    agent_type: &str,
    scope: AgentMemoryScope,
    directory: &str,
) -> Result<PathBuf, MemoryError> {
    let sanitized = sanitize_agent_type_for_path(agent_type)?;
    let path = match scope {
        AgentMemoryScope::User => config.memory_base().join("agent-memory").join(&sanitized),
        AgentMemoryScope::Project => project_config_dir(directory)
            .join("agent-memory")
            .join(&sanitized),
        AgentMemoryScope::Local => {
            if config.is_remote() {
                let root = canonical_git_root(Path::new(directory));
                config
                    .memory_base()
                    .join("projects")
                    .join(sanitize_path(&root))
                    .join("agent-memory-local")
                    .join(&sanitized)
            } else {
                project_config_dir(directory)
                    .join("agent-memory-local")
                    .join(&sanitized)
            }
        }
    };
    Ok(normalize_path(&path))
}

/// Resolve all scope roots used for ownership checks.
pub(crate) fn is_agent_memory_path(
    config: &MemoryAgentsConfig,
    absolute_path: &str,
    directory: &str,
) -> bool {
    if absolute_path.trim().is_empty() {
        return false;
    }
    let candidate = normalize_path(Path::new(absolute_path));
    for (agent_type, scope) in [
        ("*", AgentMemoryScope::User),
        ("*", AgentMemoryScope::Project),
        ("*", AgentMemoryScope::Local),
    ] {
        let root = match resolve_memory_dir(config, agent_type, scope, directory) {
            Ok(root) => root.parent().map(Path::to_path_buf).unwrap_or(root),
            Err(_) => continue,
        };
        if within(&candidate, &root) {
            return true;
        }
    }
    false
}
