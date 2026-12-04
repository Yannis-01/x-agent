//! The `Skill` tool: one model-facing tool over skills and prompt commands.
//!
//! Design (Agent-extension Command §36): commands and skills share a single
//! tool (`Skill`, `SKILL_TOOL_NAME`). The model reads the available assets and
//! their descriptions from the context injection, which is re-evaluated for
//! every request, then calls the tool by name. The tool description itself
//! names no asset (see `describe`).
//!
//! A name shared by a skill and a command is settled the same way for the
//! listing and for this tool: by the slash registry, which keeps the handler
//! registered first. Without a registry the tool falls back to "command wins".
//!
//! This module is Cordis-free so the tool can be unit-tested directly.

use serde_json::{Value, json};
use skill_command_contracts::{
    CommandCatalogService, ExtensionError, SkillCatalogService, SlashCommandRegistryService,
};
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
                "description": "Skill or command to load, exactly as named in the list of available extensions in the conversation context (e.g. `code-review` or `team:fix`)."
            }
        },
        "required": ["name"],
        "additionalProperties": false
    })
}

/// What the tool can serve right now: the catalogues and the slash registry,
/// each optional.
#[derive(Clone, Default)]
pub struct Sources {
    pub skills: Option<SkillCatalogService>,
    pub commands: Option<CommandCatalogService>,
    /// Same-name arbitration shared with the context listing. When present it
    /// decides whether a shared name loads the skill or the command.
    pub registry: Option<SlashCommandRegistryService>,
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

/// Which side owns a name shared by a skill and a command.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Owner {
    Skill,
    Command,
    /// The registry holds no record for the name, so neither side is known
    /// to own it and the catalogues decide with a fallback between them.
    Unassigned,
}

/// Decide the owner of a name the way the context listing does.
///
/// The listing comes from the slash registry, which keeps whichever handler
/// registered first, so the tool must load the same side. The registry records
/// the origin each registration was filed under, and that record is the single
/// source of truth here. It is not inferred from the description text: a skill
/// and a command may share a description, and a description can change on its
/// own, both of which would make a description comparison pick the wrong side.
///
/// A record is kept even after the asset behind it is deleted, until the next
/// synchroniser pass. While it stands it is honoured: a name recorded as a
/// command is loaded from the command catalogue only, so a deleted command
/// reports "not found" instead of silently returning a same-named skill's
/// body, which is not what the listing showed.
///
/// A name the registry does not hold (for example a disabled skill, which is
/// not registered) is left to the catalogues, which report the precise reason.
///
/// Without a registry the tool keeps its own rule: a command wins.
fn owner_of(sources: &Sources, name: &str) -> Owner {
    if sources.skills.is_none() {
        return Owner::Command;
    }
    if sources.commands.is_none() {
        return Owner::Skill;
    }
    // Without a registry nothing records which side owns a name, so no side
    // is known to own it. The catalogues then decide, command catalogue first
    // with a fallback to the skill catalogue: that is the tool's own rule
    // ("a command wins") when no listing says otherwise.
    let Some(registry) = &sources.registry else {
        return Owner::Unassigned;
    };
    match registry.origin_of(name) {
        Some(skill_command_contracts::SlashCommandOrigin::Skill) => Owner::Skill,
        Some(skill_command_contracts::SlashCommandOrigin::Command) => Owner::Command,
        // Not registered, or registered by another plugin whose assets the
        // tool does not serve: no side is known to own the name.
        _ => Owner::Unassigned,
    }
}

/// Resolve `name` to a body from the skill and command catalogues.
fn resolve(sources: &Sources, name: &str) -> Result<String, ExtensionError> {
    let not_found = || Err(ExtensionError::NotFound(name.to_owned()));
    match owner_of(sources, name) {
        // The name is a command's: only the command catalogue may answer, and
        // whatever it says is returned as is. Falling through to the skill
        // catalogue here would hand back a same-named skill's body once the
        // command is deleted, while the listing still shows the command.
        Owner::Command => match &sources.commands {
            Some(commands) => commands.load(name),
            None => not_found(),
        },
        // The name is a skill's, for the same reason.
        Owner::Skill => match &sources.skills {
            Some(skills) => skills.load(name),
            None => not_found(),
        },
        // No side is known to own the name: the catalogues decide, with the
        // command catalogue first and a fallback to the skill catalogue only
        // on an explicit "not found". Any other failure is returned as is.
        Owner::Unassigned => match &sources.commands {
            Some(commands) => match commands.load(name) {
                Ok(body) => Ok(body),
                Err(ExtensionError::NotFound(_)) => match &sources.skills {
                    Some(skills) => skills.load(name),
                    None => not_found(),
                },
                Err(error) => Err(error),
            },
            None => match &sources.skills {
                Some(skills) => skills.load(name),
                None => not_found(),
            },
        },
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
