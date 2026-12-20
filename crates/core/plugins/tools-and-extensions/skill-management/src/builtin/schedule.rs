//! 内置技能 `schedule`：远程定时调度技能，按定时计划启动远程代理。

use super::types::{BuiltinField, BuiltinSkill};

/// 内置技能 `schedule`。
pub(super) static SCHEDULE: BuiltinSkill = BuiltinSkill {
    name: "schedule",
    description: "Create, update, list, or run scheduled remote agents (triggers) that execute on a cron schedule.",
    body: include_str!("../../bundled/schedule.md"),
    when_to_use: Some(
        "When the user wants to schedule a recurring remote agent, set up automated tasks, create a cron job for CodeAgent, or manage their scheduled agents/triggers.",
    ),
    argument_hint: None,
    // 重构前还允许管理远程触发的工具；本运行时没有对应的工具，没有列入。
    allowed_tools: &["AskUserQuestion"],
    user_invocable: true,
    fields: BuiltinField {
        aliases: &[],
        required_mcp: &[],
        explicit_invocation_only: false,
        visible: None,
        reference_files: &[],
    },
};
