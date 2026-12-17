//! 内置技能 `keybindings-help`：快捷键帮助技能，说明怎样自定义客户端的快捷键。

use super::types::{BuiltinField, BuiltinSkill};

/// 快捷键自定义是否开放。本产品里没有关闭它的开关，所以总是开放。
fn customization_enabled() -> bool {
    true
}

/// 内置技能 `keybindings-help`。
pub(super) static KEYBINDINGS_HELP: BuiltinSkill = BuiltinSkill {
    name: "keybindings-help",
    description: "Use when the user wants to customize keyboard shortcuts, rebind keys, add chord bindings, or modify ~/.cac/keybindings.json. Examples: \"rebind ctrl+s\", \"add a chord shortcut\", \"change the submit key\", \"customize keybindings\".",
    body: include_str!("../../bundled/keybindings-help.md"),
    when_to_use: None,
    argument_hint: None,
    allowed_tools: &["Read"],
    user_invocable: false,
    fields: BuiltinField {
        // 随快捷键自定义的开关显示或隐藏。
        visible: Some(customization_enabled),
        aliases: &[],
        required_mcp: &[],
        explicit_invocation_only: false,
        reference_files: &[],
    },
};
