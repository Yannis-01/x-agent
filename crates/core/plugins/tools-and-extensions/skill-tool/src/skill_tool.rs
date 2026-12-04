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

/// Tool description: a fixed instruction. It deliberately does NOT list the
/// available skills and commands.
///
/// The description is produced once, at registration, while a call resolves
/// the name against the catalogues as they are at call time. Listing the
/// assets here would let the two drift apart: after a same-named asset is
/// replaced, the model would pick a name from the stale description and
/// receive a different body. The listing lives in the context injection
/// (`extension-context`), which is re-evaluated for every request, so the
/// model always sees the current assets and their descriptions there.
pub fn describe() -> String {
    String::from(
        "Load a skill or prompt command by name and follow its instructions. \
         Pass the exact name as it appears in the list of available extensions \
         in the conversation context.",
    )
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
    ///
    /// The description does not depend on the catalogues, so the result is
    /// the same for every `SkillTool` whatever sources it was built with.
    pub fn schema(&self) -> (String, String, Value) {
        (SKILL_TOOL_NAME.to_owned(), describe(), input_schema())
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
