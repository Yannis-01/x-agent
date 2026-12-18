//! Shared compatibility helpers for external asset conventions.
//!
//! This module deliberately contains format and path policy only. Catalogs remain
//! responsible for registering providers and applying Core source precedence.

use serde_json::{Map, Value};
use std::{
    collections::BTreeSet,
    env, fs,
    path::{Path, PathBuf},
};

/// Map an OpenCode tool spelling to the canonical Core tool name.
pub fn map_tool_name(name: &str) -> String {
    match name {
        "bash" => "Bash".to_owned(),
        "write" => "Write".to_owned(),
        "read" => "Read".to_owned(),
        "edit" => "Edit".to_owned(),
        "grep" => "Grep".to_owned(),
        "glob" => "Glob".to_owned(),
        "todowrite" => "TodoWrite".to_owned(),
        "question" => "AskUserQuestion".to_owned(),
        "task" => "Agent".to_owned(),
        "skill" => "Skill".to_owned(),
        "lsp" => "LSP".to_owned(),
        "websearch" => "WebSearch".to_owned(),
        "webfetch" => "WebFetch".to_owned(),
        "plan_exit" => "ExitPlanMode".to_owned(),
        "plan_enter" => "EnterPlanMode".to_owned(),
        other => other.to_owned(),
    }
}

/// Map legacy Claude/tool-runtime names to canonical Core names.
pub fn normalize_legacy_tool_name(name: &str) -> String {
    match name {
        "Task" => "Agent".to_owned(),
        "KillShell" => "TaskStop".to_owned(),
        "AgentOutputTool" | "BashOutputTool" => "TaskOutput".to_owned(),
        "dotfile" => "Dotfile".to_owned(),
        "external_directory_read" => "External_directory_read".to_owned(),
        "external_directory_write" => "External_directory_write".to_owned(),
        other => other.to_owned(),
    }
}

/// Compare permission names using the Core fallback rule.
pub fn tool_names_equal(left: &str, right: &str) -> bool {
    left == right
        || (!left.contains("__") && !right.contains("__") && left.eq_ignore_ascii_case(right))
}

/// Parse a string/array/object tool declaration into individual names.
///
/// Splitting is comma/whitespace aware outside parentheses, so `Bash(git log:*)`
/// remains one rule. An object uses truthy keys; an all-false object means `*`.
pub fn parse_tool_list(value: &Value) -> Vec<String> {
    let mut names = match value {
        Value::String(value) => split_tool_list(value),
        Value::Array(values) => values
            .iter()
            .filter_map(Value::as_str)
            .flat_map(split_tool_list)
            .collect(),
        Value::Object(values) => {
            let mut names: Vec<_> = values
                .iter()
                .filter_map(|(name, enabled)| {
                    enabled.as_bool().filter(|enabled| *enabled).map(|_| name)
                })
                .cloned()
                .collect();
            if names.is_empty() && values.values().any(Value::is_boolean) {
                names.push("*".to_owned());
            }
            names
        }
        _ => Vec::new(),
    };
    if names.iter().any(|name| name == "*") {
        return vec!["*".to_owned()];
    }
    let mut seen = BTreeSet::new();
    names.retain(|name| seen.insert(name.clone()));
    names
}

/// Parse JSON with JavaScript-style line and block comments removed.
pub fn parse_jsonc(text: &str) -> Result<Value, serde_json::Error> {
    serde_json::from_str(&strip_json_comments(text))
}

/// Remove comments without interpreting comment markers inside JSON strings.
pub fn strip_json_comments(text: &str) -> String {
    let mut output = String::with_capacity(text.len());
    let chars: Vec<char> = text.chars().collect();
    let mut index = 0;
    let mut in_string = false;
    let mut escaped = false;
    while index < chars.len() {
        let current = chars[index];
        if in_string {
            output.push(current);
            if escaped {
                escaped = false;
            } else if current == '\\' {
                escaped = true;
            } else if current == '"' {
                in_string = false;
            }
            index += 1;
            continue;
        }
        if current == '"' {
            in_string = true;
            output.push(current);
            index += 1;
        } else if current == '/' && chars.get(index + 1) == Some(&'/') {
            index += 2;
            while index < chars.len() && chars[index] != '\n' {
                index += 1;
            }
        } else if current == '/' && chars.get(index + 1) == Some(&'*') {
            index += 2;
            while index + 1 < chars.len() && !(chars[index] == '*' && chars[index + 1] == '/') {
                if chars[index] == '\n' {
                    output.push('\n');
                }
                index += 1;
            }
            index = (index + 2).min(chars.len());
        } else {
            output.push(current);
            index += 1;
        }
    }
    output
}

/// Convert OpenCode's one-based `$N` placeholders to Core's zero-based form.
pub fn convert_argument_indices(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut output = String::with_capacity(text.len());
    let mut index = 0;
    while index < chars.len() {
        if chars[index] == '$' && chars.get(index + 1).is_some_and(char::is_ascii_digit) {
            let start = index + 1;
            let mut end = start;
            while chars.get(end).is_some_and(char::is_ascii_digit) {
                end += 1;
            }
            if chars
                .get(end)
                .is_none_or(|character| !character.is_ascii_alphanumeric() && *character != '_')
            {
                let number: usize = chars[start..end]
                    .iter()
                    .collect::<String>()
                    .parse()
                    .unwrap_or(0);
                output.push('$');
                output.push_str(&number.saturating_sub(1).to_string());
                index = end;
                continue;
            }
        }
        output.push(chars[index]);
        index += 1;
    }
    output
}

/// Infer the Core remote transport from an OpenCode URL.
pub fn infer_remote_type(url: &str) -> &'static str {
    if url.contains('/') && url.to_ascii_lowercase().contains("/sse") {
        "sse"
    } else if url.starts_with("ws://") || url.starts_with("wss://") {
        "ws"
    } else {
        "http"
    }
}

/// OpenCode's semantic colors mapped to the Core palette.
pub fn map_color(color: &str) -> String {
    match color.to_ascii_lowercase().as_str() {
        "primary" => "blue".to_owned(),
        "secondary" => "purple".to_owned(),
        "accent" | "info" => "cyan".to_owned(),
        "success" => "green".to_owned(),
        "warning" => "yellow".to_owned(),
        "error" => "red".to_owned(),
        "blue" | "purple" | "green" | "yellow" | "orange" | "pink" | "red" | "cyan" => {
            color.to_owned()
        }
        _ => "blue".to_owned(),
    }
}

/// Map OpenCode model variants to Core effort values.
pub fn map_effort(variant: &str) -> Option<&'static str> {
    match variant.to_ascii_lowercase().as_str() {
        "low" | "minimal" | "none" => Some("low"),
        "medium" => Some("medium"),
        "high" | "thinking" => Some("high"),
        "max" => Some("max"),
        "xhigh" => Some("xhigh"),
        _ => None,
    }
}

/// Expand a leading `~` using the process user's home directory.
pub fn expand_tilde(path: &Path) -> PathBuf {
    if path == Path::new("~") {
        return home_dir();
    }
    path.strip_prefix("~/")
        .or_else(|_| path.strip_prefix("~\\"))
        .map(|rest| home_dir().join(rest))
        .unwrap_or_else(|_| path.to_path_buf())
}

/// Return plural-first OpenCode aliases for an asset kind.
pub fn opencode_subdirs(kind: &str) -> &'static [&'static str] {
    match kind {
        "skills" => &["skills", "skill"],
        "commands" => &["commands", "command"],
        "agents" => &["agents", "agent"],
        _ => &[],
    }
}

/// Return ancestor directories from nearest to farthest, bounded by a git root
/// and excluding the user's home directory itself.
pub fn upward_directories(cwd: &Path, project_root: Option<&Path>) -> Vec<PathBuf> {
    let cwd = normalize_path(cwd);
    let home = home_dir();
    let git_root = effective_git_root(&cwd, project_root);
    let mut current = cwd;
    let mut result = Vec::new();
    loop {
        if same_path(&current, &home) {
            break;
        }
        result.push(current.clone());
        if same_path(&current, &git_root) {
            break;
        }
        let Some(parent) = current.parent() else {
            break;
        };
        if same_path(parent, &current) {
            break;
        }
        current = parent.to_path_buf();
    }
    result
}

/// Find enabled compatibility child directories in nearest-first order.
pub fn discover_compat_dirs(
    cwd: &Path,
    project_root: Option<&Path>,
    config_dir: &str,
    kind: &str,
) -> Vec<PathBuf> {
    let mut result = Vec::new();
    let mut seen = BTreeSet::new();
    for directory in upward_directories(cwd, project_root) {
        for child in opencode_subdirs(kind).iter().copied().chain([kind]) {
            let path = directory.join(config_dir).join(child);
            if path.is_dir() {
                let key = normalize_path(&path).to_string_lossy().to_ascii_lowercase();
                if seen.insert(key) {
                    result.push(path);
                }
            }
        }
    }
    result
}

/// Compare paths after canonicalization and Windows normalization.
pub fn same_path(left: &Path, right: &Path) -> bool {
    normalize_path(left)
        .to_string_lossy()
        .eq_ignore_ascii_case(&normalize_path(right).to_string_lossy())
}

fn normalize_path(path: &Path) -> PathBuf {
    let canonical = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let text = canonical.to_string_lossy();
    let text = text
        .strip_prefix(r"\\?\")
        .or_else(|| text.strip_prefix(r"\?\"))
        .unwrap_or(&text);
    PathBuf::from(text)
}

fn effective_git_root(cwd: &Path, project_root: Option<&Path>) -> PathBuf {
    let cwd_root = find_git_root(cwd).unwrap_or_else(|| cwd.to_path_buf());
    let Some(project_root) = project_root.map(normalize_path) else {
        return cwd_root;
    };
    let session_root = find_git_root(&project_root);
    match session_root {
        Some(session) if cwd_root != session && cwd_root.starts_with(&session) => session,
        _ => cwd_root,
    }
}

fn find_git_root(start: &Path) -> Option<PathBuf> {
    let mut current = normalize_path(start);
    loop {
        if current.join(".git").exists() {
            return Some(current);
        }
        let parent = current.parent()?.to_path_buf();
        if parent == current {
            return None;
        }
        current = parent;
    }
}

fn home_dir() -> PathBuf {
    env::var_os("USERPROFILE")
        .or_else(|| env::var_os("HOME"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
}

fn split_tool_list(value: &str) -> Vec<String> {
    let mut result = Vec::new();
    let mut current = String::new();
    let mut depth = 0usize;
    for character in value.chars() {
        match character {
            '(' => {
                depth += 1;
                current.push(character);
            }
            ')' => {
                depth = depth.saturating_sub(1);
                current.push(character);
            }
            ',' => {
                if depth == 0 {
                    if !current.trim().is_empty() {
                        result.push(current.trim().to_owned());
                        current.clear();
                    }
                } else {
                    current.push(character);
                }
            }
            character if character.is_whitespace() => {
                if depth == 0 {
                    if !current.trim().is_empty() {
                        result.push(current.trim().to_owned());
                        current.clear();
                    }
                } else {
                    current.push(character);
                }
            }
            _ => current.push(character),
        }
    }
    if !current.trim().is_empty() {
        result.push(current.trim().to_owned());
    }
    result
}

/// Read a record from a parsed JSON object without repeating object checks.
pub fn object_record(value: &Value, key: &str) -> Map<String, Value> {
    value
        .get(key)
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default()
}

#[cfg(test)]
#[path = "../tests/unit/compat/tests.rs"]
mod tests;
