//! 内置技能 `batch`：批量作业技能，在各自的 git 工作树里并行完成一项大规模改动。

use super::types::{BuiltinField, BuiltinSkill};

/// 内置技能 `batch`。
pub(super) static BATCH: BuiltinSkill = BuiltinSkill {
    name: "batch",
    description: "Research and plan a large-scale change, then execute it in parallel across 5–30 isolated worktree agents that each open a PR.",
    body: include_str!("../../bundled/batch.md"),
    when_to_use: Some(
        "Use when the user wants to make a sweeping, mechanical change across many files (migrations, refactors, bulk renames) that can be decomposed into independent parallel units.",
    ),
    argument_hint: Some("<instruction>"),
    allowed_tools: &[],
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
