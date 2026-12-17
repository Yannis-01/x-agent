//! 内置技能 `debug`：调试日志技能，帮助用户排查当前会话里的问题。

use super::types::{BuiltinField, BuiltinSkill};

/// 内置技能 `debug`。
pub(super) static DEBUG: BuiltinSkill = BuiltinSkill {
    name: "debug",
    description: "Enable debug logging for this session and help diagnose issues",
    body: include_str!("../../bundled/debug.md"),
    when_to_use: None,
    argument_hint: Some("[issue description]"),
    allowed_tools: &["Read"],
    user_invocable: true,
    fields: BuiltinField {
        // 只在用户点名时执行，不列入给模型的清单。
        explicit_invocation_only: true,
        aliases: &[],
        required_mcp: &[],
        visible: None,
        reference_files: &[],
    },
};
