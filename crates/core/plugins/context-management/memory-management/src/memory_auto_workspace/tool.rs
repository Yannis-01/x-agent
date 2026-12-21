//! Extractor tool projection, refresh wrapper and runtime canUseTool semantics.

use context_management_contracts::memory::{EXTRACTOR_ALLOWED_TOOL_NAMES, MemoryToolDecision};
use serde_json::Value;

use crate::memory_auto_workspace::delta::path_within_directory;

const DENY_MESSAGE: &str =
    "only Read/Grep/Glob, read-only Bash, Edit/Write within autoMemDir are allowed";
const WINDOWS_SHELL_MESSAGE: &str =
    "head/tail are not available on Windows; use the Read tool with offset and limit";
const READ_ONLY_COMMANDS: &[&str] = &[
    "ls", "dir", "pwd", "cat", "grep", "rg", "find", "wc", "stat", "echo", "type", "head", "tail",
    "file", "basename", "dirname", "which",
];
const GIT_READ_ONLY_SUBCOMMANDS: &[&str] = &["status", "diff", "log", "show", "rev-parse"];

fn schema_name(value: &Value) -> Option<&str> {
    value.get("name").and_then(Value::as_str).or_else(|| {
        value
            .get("function")
            .and_then(|function| function.get("name"))
            .and_then(Value::as_str)
    })
}

/// Project tool schemas using a whitelist; `ToolSearch` is retained with defer_loading.
pub fn project_tool_schemas(schemas: &[Value], allowed: &[&str]) -> Vec<Value> {
    schemas
        .iter()
        .filter_map(|schema| {
            let name = schema_name(schema)?;
            if !allowed.contains(&name) {
                return None;
            }
            let mut projected = schema.clone();
            if name == "ToolSearch"
                && let Some(object) = projected.as_object_mut()
            {
                object.insert("defer_loading".into(), Value::Bool(true));
            }
            Some(projected)
        })
        .collect()
}

/// Tool whitelist projector with refresh wrapper preventing MCP reconnect leakage.
#[derive(Debug, Clone)]
pub struct ToolProjector {
    allowed: Vec<String>,
}

impl ToolProjector {
    /// Create a projector from an explicit allowlist.
    pub fn new(allowed: &[&str]) -> Self {
        Self {
            allowed: allowed.iter().map(|name| (*name).to_owned()).collect(),
        }
    }

    /// Default extractor projector.
    pub fn extractor() -> Self {
        Self::new(EXTRACTOR_ALLOWED_TOOL_NAMES)
    }

    /// Project a fresh tool list (used by `refreshTools`).
    pub fn refresh_tools(&self, schemas: &[Value]) -> Vec<Value> {
        let allowed: Vec<&str> = self.allowed.iter().map(String::as_str).collect();
        project_tool_schemas(schemas, &allowed)
    }
}

fn file_path(input: &Value) -> Option<&str> {
    input
        .get("file_path")
        .or_else(|| input.get("path"))
        .or_else(|| input.get("filePath"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
}

fn command(input: &Value) -> Option<&str> {
    input
        .get("command")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
}

fn bash_denial(command: &str) -> Option<String> {
    if command.contains([';', '|', '&', '>', '<', '`', '\n', '\r']) || command.contains("$(") {
        return Some(DENY_MESSAGE.into());
    }
    let tokens: Vec<&str> = command.split_whitespace().collect();
    let Some(first) = tokens.first() else {
        return Some(DENY_MESSAGE.into());
    };
    let first_name = first
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(first)
        .to_ascii_lowercase();
    if cfg!(windows) && matches!(first_name.as_str(), "head" | "tail") {
        return Some(WINDOWS_SHELL_MESSAGE.into());
    }
    if first_name == "git" {
        let subcommand = tokens
            .get(1)
            .map(|value| value.to_ascii_lowercase())
            .unwrap_or_default();
        if GIT_READ_ONLY_SUBCOMMANDS.contains(&subcommand.as_str()) {
            return None;
        }
        return Some(DENY_MESSAGE.into());
    }
    if !READ_ONLY_COMMANDS.contains(&first_name.as_str()) {
        return Some(DENY_MESSAGE.into());
    }
    None
}

/// Evaluate extractor tool permissions (`createAutoMemCanUseTool` semantics).
pub fn can_use_tool(tool_name: &str, input: &Value, auto_mem_dir: &str) -> MemoryToolDecision {
    match tool_name {
        "Read" | "Grep" | "Glob" | "ToolSearch" => MemoryToolDecision::Allow,
        "Edit" | "Write" => {
            let Some(path) = file_path(input) else {
                return MemoryToolDecision::Deny {
                    message: DENY_MESSAGE.into(),
                };
            };
            let resolved = if std::path::Path::new(path).is_absolute() {
                path.to_owned()
            } else {
                format!(
                    "{}/{}",
                    auto_mem_dir.trim_end_matches(['/', '\\']),
                    path.trim_start_matches(['/', '\\'])
                )
            };
            if path_within_directory(auto_mem_dir, &resolved) {
                MemoryToolDecision::Allow
            } else {
                MemoryToolDecision::Deny {
                    message: DENY_MESSAGE.into(),
                }
            }
        }
        "Bash" => {
            let Some(command) = command(input) else {
                return MemoryToolDecision::Deny {
                    message: DENY_MESSAGE.into(),
                };
            };
            match bash_denial(command) {
                Some(message) => MemoryToolDecision::Deny { message },
                None => MemoryToolDecision::Allow,
            }
        }
        _ => MemoryToolDecision::Deny {
            message: DENY_MESSAGE.into(),
        },
    }
}
