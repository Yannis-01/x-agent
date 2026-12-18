//! 内置技能 `remember`：审阅自动记忆条目，提出归并到 `AGENTS.md` 等文件的建议。
//!
//! 这个技能与重构前一样保持关闭：重构前的登记函数在第一行就返回，从未登记它。
//! 它依赖的自动记忆在本运行时没有对应项，正文里对记忆条目的分类和归并因此
//! 没有可操作的对象。正文按重构前的原文保存在 `bundled/remember.md`。

use super::types::{BuiltinField, BuiltinSkill};

/// 内置技能 `remember`。当前没有登记，见模块说明。
#[allow(dead_code)]
pub(super) static REMEMBER: BuiltinSkill = BuiltinSkill {
    name: "remember",
    description: "Review auto-memory entries and propose promotions to AGENTS.md, \
        AGENTS.local.md, or shared memory. Also detects outdated, conflicting, and \
        duplicate entries across memory layers.",
    body: include_str!("../../bundled/remember.md"),
    when_to_use: Some(
        "Use when the user wants to review, organize, or promote their auto-memory \
         entries. Also useful for cleaning up outdated or conflicting entries across \
         AGENTS.md, AGENTS.local.md, and auto-memory.",
    ),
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
