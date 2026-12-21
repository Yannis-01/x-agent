//! Model write gate (`createAutoMemCanUseTool` semantics).

use serde_json::Value;

use context_management_contracts::memory::MemoryToolDecision;

use crate::memory_workspace::is_auto_mem_path;

const DENY_MESSAGE: &str =
    "only Read/Grep/Glob, read-only Bash, Edit/Write within autoMemDir are allowed";
const WINDOWS_SHELL_MESSAGE: &str =
    "head/tail are not available on Windows; use the Read tool with offset and limit";
const READ_ONLY_COMMANDS: [&str; 17] = [
    "ls", "dir", "pwd", "cat", "grep", "rg", "find", "wc", "stat", "echo", "type", "head", "tail",
    "file", "basename", "dirname", "which",
];
const GIT_READ_ONLY_SUBCOMMANDS: [&str; 5] = ["status", "diff", "log", "show", "rev-parse"];

fn file_path(input: &Value) -> Option<&str> {
    input
        .get("file_path")
        .or_else(|| input.get("path"))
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
        if subcommand == "branch" {
            let mutating = tokens.iter().skip(2).any(|arg| {
                matches!(
                    *arg,
                    "-d" | "-D" | "-m" | "-M" | "-c" | "-C" | "--delete" | "--move" | "--copy"
                )
            });
            if !mutating {
                return None;
            }
        }
        return Some(DENY_MESSAGE.into());
    }
    if !READ_ONLY_COMMANDS.contains(&first_name.as_str()) {
        return Some(DENY_MESSAGE.into());
    }
    if cfg!(windows) && matches!(first_name.as_str(), "head" | "tail") {
        return Some(WINDOWS_SHELL_MESSAGE.into());
    }
    None
}

/// Evaluate the model memory write tool gate.
pub fn can_use_tool(tool_name: &str, input: &Value, auto_mem_dir: &str) -> MemoryToolDecision {
    match tool_name {
        "Read" | "Grep" | "Glob" | "ToolSearch" => MemoryToolDecision::Allow,
        "Edit" | "Write" => {
            let Some(path) = file_path(input) else {
                return MemoryToolDecision::Deny {
                    message: DENY_MESSAGE.into(),
                };
            };
            if is_auto_mem_path(path, auto_mem_dir) {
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

/// Reusable closure-compatible gate for an auto memory directory.
#[derive(Debug, Clone)]
pub struct AutoMemCanUseTool {
    auto_mem_dir: String,
}

impl AutoMemCanUseTool {
    /// Create a gate bound to one auto memory directory.
    pub fn new(auto_mem_dir: impl Into<String>) -> Self {
        Self {
            auto_mem_dir: auto_mem_dir.into(),
        }
    }

    /// Evaluate a tool call for this gate.
    pub fn call(&self, tool_name: &str, input: &Value) -> MemoryToolDecision {
        can_use_tool(tool_name, input, &self.auto_mem_dir)
    }
}

/// Create the model write gate for one auto memory directory.
pub fn create_auto_mem_can_use_tool(auto_mem_dir: impl Into<String>) -> AutoMemCanUseTool {
    AutoMemCanUseTool::new(auto_mem_dir)
}
