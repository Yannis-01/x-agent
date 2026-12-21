//! Memory path normalization and detection predicates.
//!
//! TODO(memory-external: tool-domain consumers in tool-fs, tool-fs-search
//! and tool-shell are not wired to this memory_detection interface because those
//! crates belong to another responsibility domain; AR-MEM-MD01..AR-MEM-MD05 define
//! collapse/badge and Read/shell command recognition calls there. Current
//! workaround: memory-workspace exposes is_memory_file, is_memory_directory,
//! is_auto_managed_memory_pattern and is_shell_command_targeting_memory (plus
//! MemoryWorkspaceApi::is_memory_file) for those callers. Unblock by wiring the
//! tool-domain Read/Grep/Glob/Bash paths to these APIs.)

use std::{
    collections::HashSet,
    path::{Component, Path, PathBuf},
};

use context_management_contracts::memory::SessionFileType;

use crate::memory_workspace::MemoryWorkspaceConfig;

/// Normalize a path lexically without touching disk.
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

fn within_key(key: &str, root_key: &str) -> bool {
    !root_key.is_empty()
        && key.len() > root_key.len()
        && key.starts_with(root_key)
        && key.as_bytes().get(root_key.len()) == Some(&b'/')
}

pub(crate) fn is_within_directory(path: &Path, directory: &Path) -> bool {
    within_key(&path_key(path), &path_key(directory))
}

fn resolve_target(file_path: &str, auto_mem_dir: &str) -> Option<(PathBuf, PathBuf)> {
    if file_path.trim().is_empty() || auto_mem_dir.trim().is_empty() {
        return None;
    }
    let root = normalize_path(Path::new(auto_mem_dir));
    let raw = Path::new(file_path);
    let target = if raw.is_absolute() {
        normalize_path(raw)
    } else {
        normalize_path(&root.join(raw))
    };
    Some((root, target))
}

/// Whether a file path is inside the auto-memory directory after normalization.
pub fn is_auto_mem_path(file_path: &str, auto_mem_dir: &str) -> bool {
    let Some((root, target)) = resolve_target(file_path, auto_mem_dir) else {
        return false;
    };
    within_key(&path_key(&target), &path_key(&root))
}

/// Detect session memory/transcript files.
pub fn detect_session_file_type(path: &str) -> Option<SessionFileType> {
    let key = path_key(Path::new(path));
    if key.contains("/session-memory/") && key.ends_with(".md") {
        return Some(SessionFileType::SessionMemory);
    }
    if key.contains("/projects/") && key.ends_with(".jsonl") {
        return Some(SessionFileType::SessionTranscript);
    }
    None
}

fn is_user_managed_file(key: &str) -> bool {
    let name = key.rsplit('/').next().unwrap_or(key);
    name.eq_ignore_ascii_case("AGENTS.md")
        || name.eq_ignore_ascii_case("AGENTS.local.md")
        || (key.contains("/.cac/rules/") && key.ends_with(".md"))
}

fn has_managed_segment(key: &str) -> bool {
    let parts: HashSet<&str> = key.split('/').filter(|part| !part.is_empty()).collect();
    parts.contains("auto-memory")
        || parts.contains("agent-memory")
        || parts.contains("agent-memory-local")
}

/// Detect managed memory files for tool result folding and command checks.
pub fn is_memory_file(file_path: &str) -> bool {
    if file_path.trim().is_empty() {
        return false;
    }
    let key = path_key(Path::new(file_path));
    if is_user_managed_file(&key) {
        return false;
    }
    if detect_session_file_type(file_path).is_some() {
        return true;
    }
    if key.contains("/projects/") && key.contains("/memory/") && key.ends_with(".md") {
        return true;
    }
    if has_managed_segment(&key) {
        return true;
    }
    let config = MemoryWorkspaceConfig::default();
    let base_key = path_key(&config.memory_base());
    if within_key(&key, &base_key) && key.contains("/agent-memory/") {
        return true;
    }
    if let Some(override_dir) =
        crate::memory_workspace::env_access::var("CODEAGENT3_MEMORY_DIR_OVERRIDE")
    {
        return within_key(&key, &path_key(Path::new(&override_dir)));
    }
    false
}

/// Detect memory-related directories.
pub fn is_memory_directory(path: &str) -> bool {
    if path.trim().is_empty() {
        return false;
    }
    let key = path_key(Path::new(path));
    let parts: Vec<&str> = key.split('/').filter(|part| !part.is_empty()).collect();
    parts.iter().any(|part| {
        matches!(
            *part,
            "agent-memory"
                | "agent-memory-local"
                | "auto-memory"
                | "session-memory"
                | "projects"
                | "memory"
        )
    })
}

/// Detect managed-memory glob/pattern strings.
pub fn is_auto_managed_memory_pattern(pattern: &str) -> bool {
    if pattern.trim().is_empty() {
        return false;
    }
    let normalized = pattern.replace('\\', "/");
    let lower = normalized.to_ascii_lowercase();
    if lower.contains("session-memory")
        && (lower.ends_with(".md") || lower.ends_with('*') || lower.contains("/session-memory/"))
    {
        return true;
    }
    if (lower.contains("agent-memory/") || lower.contains("agent-memory-local/"))
        && MemoryWorkspaceConfig::default().auto_memory_enabled()
    {
        return true;
    }
    lower.contains("auto-memory")
}

fn normalize_shell_token(token: &str) -> String {
    let token = token.trim_matches(|c| matches!(c, '"' | '\'' | '`' | ',' | ';'));
    #[cfg(windows)]
    {
        let bytes = token.as_bytes();
        if bytes.len() > 2 && bytes[0] == b'/' && bytes[1].is_ascii_alphabetic() && bytes[2] == b'/'
        {
            let mut converted = String::with_capacity(token.len());
            converted.push(char::from(bytes[1]).to_ascii_uppercase());
            converted.push(':');
            converted.push_str(&token[2..]);
            return converted;
        }
    }
    token.to_owned()
}

fn looks_like_path(token: &str) -> bool {
    let bytes = token.as_bytes();
    token.starts_with('/')
        || token.starts_with("~/")
        || token.starts_with("~\\")
        || (bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':')
        || token.contains('/')
        || token.contains('\\')
}

/// Check whether a shell command targets a managed memory path.
pub fn is_shell_command_targeting_memory(command: &str) -> bool {
    if command.trim().is_empty() {
        return false;
    }
    let config = MemoryWorkspaceConfig::default();
    let prefixes = [
        config.user_dir(),
        config.memory_base(),
        config.auto_memory_dir(""),
    ];
    let lower_command = command.replace('\\', "/").to_ascii_lowercase();
    for prefix in prefixes {
        let key = path_key(&prefix);
        if !key.is_empty() && lower_command.contains(&key) {
            return true;
        }
    }
    command
        .split_whitespace()
        .map(normalize_shell_token)
        .filter(|token| looks_like_path(token))
        .any(|token| is_memory_file(&token))
}

/// Whether a path belongs to a managed memory location for a config.
pub fn is_managed_memory_path(path: &str, config: &MemoryWorkspaceConfig) -> bool {
    let key = path_key(Path::new(path));
    within_key(&key, &path_key(&config.managed_dir()))
        || within_key(&key, &path_key(&config.memory_base().join("managed")))
}

/// Delete whitelist: AutoMem, AgentMemory project, AgentMemory user only.
pub fn is_deletable_memory_path(
    path: &str,
    directory: &str,
    config: &MemoryWorkspaceConfig,
) -> bool {
    if path.trim().is_empty() {
        return false;
    }
    let raw = Path::new(path);
    if !raw.is_absolute() {
        return false;
    }
    let normalized = normalize_path(raw);
    let key = path_key(&normalized);
    if is_remote_memory_path(&key, config) {
        return false;
    }
    if key.contains("/agent-memory-local/") || is_managed_memory_path(path, config) {
        return false;
    }
    let auto_key = path_key(&config.auto_memory_dir(directory));
    if within_key(&key, &auto_key) {
        return true;
    }
    let user_agent = config.memory_base().join("agent-memory");
    if within_key(&key, &path_key(&user_agent)) {
        return true;
    }
    let project_agent = config.project_config_dir(directory).join("agent-memory");
    within_key(&key, &path_key(&project_agent))
}

/// Whether a normalized path key falls under the REMOTE memory mount or base.
fn is_remote_memory_path(key: &str, config: &MemoryWorkspaceConfig) -> bool {
    if config.remote_memory_base
        && let Some(base) = &config.memory_base
        && within_key(key, &path_key(base))
    {
        return true;
    }
    crate::memory_workspace::env_access::var("CODEAGENT3_REMOTE_MEMORY_DIR")
        .is_some_and(|remote| within_key(key, &path_key(Path::new(&remote))))
}
