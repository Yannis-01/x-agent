//! 内置技能 `doctor`：诊断技能的使用情况。

use super::types::{BuiltinField, BuiltinSkill};

/// 内置技能 `doctor`。
pub(super) static DOCTOR: BuiltinSkill = BuiltinSkill {
    name: "doctor",
    description: "Use when the user wants to find enabled skills that have never been used in conversation history, and optionally disable them; or when the user wants to see and re-enable disabled skills; or when the user wants to analyze context token impact of enabled skills",
    body: include_str!("../../bundled/doctor.md"),
    when_to_use: None,
    argument_hint: Some("[unused | disabled | tokens]"),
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
