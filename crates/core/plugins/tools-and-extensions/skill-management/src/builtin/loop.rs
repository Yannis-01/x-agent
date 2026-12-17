//! 内置技能 `loop`：定时循环技能，按固定间隔重复执行一条提示词或斜杠命令。

use super::types::{BuiltinField, BuiltinSkill};

/// 内置技能 `loop`。
pub(super) static LOOP: BuiltinSkill = BuiltinSkill {
    name: "loop",
    description: "Run a prompt or slash command on a recurring interval (e.g. /loop 5m /foo, defaults to 10m)",
    body: include_str!("../../bundled/loop.md"),
    when_to_use: None,
    argument_hint: Some("[interval] <prompt>"),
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
