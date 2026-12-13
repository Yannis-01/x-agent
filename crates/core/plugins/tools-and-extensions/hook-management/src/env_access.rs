//! Environment keys consumed by this component. All reads are scoped to its identity.
use environment_management_contracts::Field;

pub(super) const CONCURRENCY: &str = "CODEAGENT3_HOOK_MAX_CONCURRENCY";
pub(super) const DEFAULT_CONCURRENCY: u64 = 3;

environment_management_contracts::declare!(
    crate::PLUGIN_ID,
    Field::new("CODEAGENT3_HOOK_AGENT_TIMEOUT_MS"),
    Field::new("CODEAGENT3_HOOK_CALLBACK_TIMEOUT_MS"),
    Field::new("CODEAGENT3_HOOK_COMMAND_TIMEOUT_MS"),
    Field::new("CODEAGENT3_HOOK_HTTP_TIMEOUT_MS"),
    Field::new(CONCURRENCY)
        .integer(1..=20, DEFAULT_CONCURRENCY)
        .description("Maximum parallel command hooks"),
    Field::new("CODEAGENT3_HOOK_MCP_TOOL_TIMEOUT_MS"),
    Field::new("CODEAGENT3_HOOK_PROMPT_TIMEOUT_MS"),
    Field::new("PATH"),
    Field::new("ProgramFiles"),
    Field::new("ProgramFiles(x86)"),
);
