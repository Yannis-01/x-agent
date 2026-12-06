//! Per-dialect protocol selection; policy and final permission decisions live outside codecs.
mod claude;
mod codeagent;
mod codex;
use hook_management_contracts::*;
pub(crate) fn decode(
    call: &HookInvocation,
    output: HookRawOutput,
) -> Result<HookResult, HookError> {
    match call.origin.dialect {
        HookDialect::CodeAgent => codeagent::decode(
            &call.request.hook_name,
            output,
            matches!(call.definition.handler, HookHandler::Command { .. }),
        ),
        HookDialect::Claude => claude::decode(call, output),
        HookDialect::Codex => codex::decode(call, output),
    }
}
pub(crate) const CLAUDE_EVENTS: &[&str] = &[
    "SessionStart",
    "Setup",
    "InstructionsLoaded",
    "UserPromptSubmit",
    "UserPromptExpansion",
    "PreSkillShellCommand",
    "MessageDisplay",
    "PreToolUse",
    "PermissionRequest",
    "PermissionDenied",
    "PostToolUse",
    "PostToolUseFailure",
    "PostToolBatch",
    "Notification",
    "SubagentStart",
    "SubagentStop",
    "TaskCreated",
    "TaskCompleted",
    "Stop",
    "StopFailure",
    "TeammateIdle",
    "ConfigChange",
    "CwdChanged",
    "DirectoryAdded",
    "FileChanged",
    "WorktreeCreate",
    "WorktreeRemove",
    "PreCompact",
    "PostCompact",
    "PreModelSwitch",
    "PostModelSwitch",
    "SessionEnd",
    "Elicitation",
    "ElicitationResult",
];
pub(crate) const CODEX_EVENTS: &[&str] = &[
    "SessionStart",
    "UserPromptSubmit",
    "PreToolUse",
    "PermissionRequest",
    "PostToolUse",
    "Stop",
    "SubagentStart",
    "SubagentStop",
    "PreCompact",
    "PostCompact",
    "SessionEnd",
    "PreModelRequest",
    "PostModelRequest",
    "Interrupt",
];
pub(crate) fn accepts(dialect: HookDialect, event: &str) -> bool {
    match dialect {
        HookDialect::CodeAgent => hook_management_contracts::canonical_event(event).is_some(),
        HookDialect::Claude => CLAUDE_EVENTS.contains(&event),
        HookDialect::Codex => CODEX_EVENTS.contains(&event),
    }
}
