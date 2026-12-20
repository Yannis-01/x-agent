//! 内置技能 `stuck`：诊断本机上卡住或变慢的 CodeAgent 会话。
//!
//! 这个技能与重构前一样保持关闭：重构前的登记函数在第一行就返回，从未登记它。
//! 正文针对重构前的产品写成，要求把诊断报告发到一个 Slack 内部频道，并引用了
//! 只有重构前才有的工具。正文按重构前的原文保存在 `bundled/stuck.md`，启用
//! 之前需要按本运行时改写。

use super::types::{BuiltinField, BuiltinSkill};

/// 内置技能 `stuck`。当前没有登记，见模块说明。
#[allow(dead_code)]
pub(super) static STUCK: BuiltinSkill = BuiltinSkill {
    name: "stuck",
    description: "Investigate frozen/stuck/slow CodeAgent sessions on this machine and \
        post a diagnostic report to #CodeAgent-feedback.",
    body: include_str!("../../bundled/stuck.md"),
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
