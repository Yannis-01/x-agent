//! 内置技能 `update-config`：配置更新技能，修改 `settings.json` 配置文件。

use super::types::{BuiltinField, BuiltinSkill};

/// 内置技能 `update-config`。
pub(super) static UPDATE_CONFIG: BuiltinSkill = BuiltinSkill {
    name: "update-config",
    description: "Use this skill to configure the CodeAgent harness via settings.json. Automated behaviors (\"from now when X\", \"each time X\", \"whenever X\", \"before/after X\") require hooks configured in settings.json - the harness executes these, not CodeAgent, so memory/preferences cannot fulfill them. Also use for: permissions (\"allow X\", \"add permission\", \"move permission to\"), env vars (\"set X=Y\"), hook troubleshooting, or any changes to settings.json/settings.local.json files. Examples: \"allow npm commands\", \"add bq permission to global settings\", \"move permission to user settings\", \"set DEBUG=true\", \"when CodeAgent stops show X\".",
    body: include_str!("../../bundled/update-config.md"),
    when_to_use: None,
    argument_hint: None,
    allowed_tools: &["Read", "Edit"],
    user_invocable: true,
    fields: BuiltinField {
        aliases: &[],
        required_mcp: &[],
        explicit_invocation_only: false,
        visible: None,
        reference_files: &[],
    },
};
