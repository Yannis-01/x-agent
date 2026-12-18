//! 内置技能 `skillify`：技能生成技能，把这次会话里重复执行过的流程整理成一个技能。

use super::types::{BuiltinField, BuiltinSkill};

/// 内置技能 `skillify`。
pub(super) static SKILLIFY: BuiltinSkill = BuiltinSkill {
    name: "skillify",
    description: "Capture this session's repeatable process into a skill. Call at end of the process you want to capture with an optional description.",
    body: include_str!("../../bundled/skillify.md"),
    when_to_use: None,
    argument_hint: Some("[description of the process you want to capture]"),
    allowed_tools: &[
        "Read",
        "Write",
        "Edit",
        "Glob",
        "Grep",
        "AskUserQuestion",
        "Bash(mkdir:*)",
    ],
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
