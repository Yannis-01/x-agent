//! 内置技能 `slim-permission-prompts`：权限精简技能，为常用的只读操作添加免确认规则。

use super::types::{BuiltinField, BuiltinSkill};

/// 内置技能 `slim-permission-prompts`。
pub(super) static SLIM_PERMISSION_PROMPTS: BuiltinSkill = BuiltinSkill {
    name: "slim-permission-prompts",
    description: "Analyzes historical Bash and MCP logs for read-only calls, then deploys a prioritized allowlist to .cac/settings.json to streamline the auth flow.",
    body: include_str!("../../bundled/slim-permission-prompts.md"),
    when_to_use: None,
    argument_hint: None,
    allowed_tools: &[],
    user_invocable: true,
    fields: BuiltinField {
        aliases: &[],
        required_mcp: &[],
        explicit_invocation_only: false,
        visible: None,
        reference_files: &[],
    },
};
