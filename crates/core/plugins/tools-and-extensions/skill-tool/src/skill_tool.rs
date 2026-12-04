//! The `Skill` tool: one model-facing tool over skills and prompt commands.
//!
//! Design (Agent-extension Command §36): commands and skills share a single
//! tool (`Skill`, `SKILL_TOOL_NAME`). The model discovers assets through the
//! tool description, which lists every available skill/command with its
//! description, then calls the tool by name. On a name collision a command
//! wins over a skill.
//!
//! This module is Cordis-free so the tool can be unit-tested directly.

use serde_json::{Value, json};
use skill_command_contracts::{CommandCatalogService, ExtensionError, SkillCatalogService};
use tool_execution_contracts::{ToolExecutionMode, ToolName, ToolRuntimeError};

/// `SKILL_TOOL_NAME` from the design.
pub const SKILL_TOOL_NAME: &str = "Skill";

/// Argument schema the model sees: `{ "name": "<skill-or-command>" }`.
pub fn input_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "name": {
                "type": "string",
                "description": "Skill or command to load, exactly as listed in the tool description (e.g. `code-review` or `team:fix`)."
            }
        },
        "required": ["name"],
        "additionalProperties": false
    })
}

/// What the tool can serve right now: neither, either, or both catalogues.
#[derive(Clone, Default)]
pub struct Sources {
    pub skills: Option<SkillCatalogService>,
    pub commands: Option<CommandCatalogService>,
}

impl Sources {
    pub fn is_empty(&self) -> bool {
        self.skills.is_none() && self.commands.is_none()
    }
}

/// One row of the listing.
struct Entry {
    name: String,
    description: String,
}

/// Build the listing the model reads. Commands are listed first and win
/// collisions; disabled skills are omitted because they cannot be invoked.
fn entries(sources: &Sources) -> Vec<Entry> {
    let mut out: Vec<Entry> = Vec::new();
    if let Some(commands) = &sources.commands
        && let Ok(list) = commands.list()
    {
        out.extend(list.into_iter().map(|c| Entry {
            name: c.name,
            description: c.description,
        }));
    }
    if let Some(skills) = &sources.skills
        && let Ok(list) = skills.list()
    {
        for s in list {
            if s.enabled && !out.iter().any(|e| e.name == s.name) {
                out.push(Entry {
                    name: s.name,
                    description: s.description,
                });
            }
        }
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

/// Tool description: a short instruction plus the live listing.
pub fn describe(sources: &Sources) -> String {
    let items = entries(sources);
    let mut text = String::from(
        "Load a skill or prompt command by name and follow its instructions. \
         Available skills and commands are listed below; pass the exact name.",
    );
    if items.is_empty() {
        text.push_str("\n\n(no skills or commands are currently available)");
        return text;
    }
    text.push_str("\n\nAvailable:");
    for e in &items {
        text.push_str(&format!("\n- {}: {}", e.name, e.description));
    }
    text
}

/// Resolve `name` to a body. Commands take precedence over skills.
fn resolve(sources: &Sources, name: &str) -> Result<String, ExtensionError> {
    // 只有命令目录明确回答“没有这个名称”时才回退到技能目录。其他失败
    // （目录不可用、资产被锁定）必须原样返回：静默回退会让模型收到另一份
    // 指令，而工具描述里列出的却是命令。
    if let Some(commands) = &sources.commands {
        match commands.load(name) {
            Ok(body) => return Ok(body),
            Err(ExtensionError::NotFound(_)) => {}
            Err(error) => return Err(error),
        }
    }
    if let Some(skills) = &sources.skills {
        return skills.load(name);
    }
    // Only commands exist: surface the command catalogue's own error.
    match &sources.commands {
        Some(c) => c.load(name),
        None => Err(ExtensionError::NotFound(name.to_owned())),
    }
}

/// Map a catalogue error onto the tool-runtime error surface the kernel
/// branches on. An unknown name is a model mistake (InvalidInput); a
/// disabled asset is a policy refusal (Execution). `InvalidInput.name` is
/// always the tool, never the asset, so the kernel can route on it.
fn to_runtime_error(error: ExtensionError) -> ToolRuntimeError {
    let tool = ToolName::new(SKILL_TOOL_NAME).expect("SKILL_TOOL_NAME is a valid tool name");
    match error {
        ExtensionError::Invalid(_, detail) => ToolRuntimeError::InvalidInput { name: tool, detail },
        ExtensionError::NotFound(asset) => ToolRuntimeError::InvalidInput {
            name: tool,
            detail: format!("{asset} is not an available skill or command"),
        },
        ExtensionError::Disabled(asset) => ToolRuntimeError::Execution {
            detail: format!("{asset} is disabled"),
        },
        other => ToolRuntimeError::Execution {
            detail: other.to_string(),
        },
    }
}

/// Everything the executor needs, captured by the registration.
#[derive(Clone)]
pub struct SkillTool {
    sources: Sources,
}

impl SkillTool {
    pub fn new(sources: Sources) -> Self {
        Self { sources }
    }

    /// `(name, description, input_schema)` for `ToolDefinition::new`.
    pub fn schema(&self) -> (String, String, Value) {
        (
            SKILL_TOOL_NAME.to_owned(),
            describe(&self.sources),
            input_schema(),
        )
    }

    /// Loading a prompt is a read; it does not touch shared state, so calls
    /// may run in parallel with other tools.
    pub fn execution_mode(&self, _arguments: &Value) -> ToolExecutionMode {
        ToolExecutionMode::Parallel
    }

    /// Run one call. The body is returned as text so the model reads it as
    /// instructions to follow.
    pub fn execute(&self, arguments: &Value) -> Result<String, ToolRuntimeError> {
        let name = arguments
            .get("name")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|n| !n.is_empty())
            .ok_or_else(|| ToolRuntimeError::InvalidInput {
                name: ToolName::new(SKILL_TOOL_NAME).expect("SKILL_TOOL_NAME is a valid tool name"),
                detail: "argument `name` must be a non-empty string".to_owned(),
            })?;
        match resolve(&self.sources, name) {
            Ok(body) => Ok(body),
            Err(error) => Err(to_runtime_error(error)),
        }
    }
}

#[cfg(test)]
#[path = "../tests/unit/skill_tool.rs"]
mod tests;
