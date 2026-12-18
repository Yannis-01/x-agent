//! 内置技能 `loop`：定时循环技能，按固定间隔重复执行一条提示词或斜杠命令。

use super::types::{BuiltinField, BuiltinSkill};

/// 内置技能 `loop`。
pub(super) static LOOP: BuiltinSkill = BuiltinSkill {
    name: "loop",
    description: "Run a prompt or slash command on a recurring interval (e.g. /loop 5m /foo, defaults to 10m)",
    body: include_str!("../../bundled/loop.md"),
    when_to_use: Some(
        "When the user wants to set up a recurring task, poll for status, or run something \
         repeatedly on an interval (e.g. \"check the deploy every 5 minutes\", \"keep running \
         /babysit-prs\"). Do NOT invoke for one-off tasks.",
    ),
    argument_hint: Some("[interval] <prompt>"),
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
