//! 规则变化后对外发布的 permission.rules_updated 事件。
use crate::contracts::services::permission::events::{
    PermissionRulesUpdatedProperties, event_timestamp,
};
use std::collections::BTreeMap;
/// 根据一批规则生成 `permission.rules_updated` 事件的内容，规则按来源分组。
/// 规则属于某个会话时带上会话 ID；工作区级的规则没有会话。
pub fn rules_updated_event(
    scope: &crate::contracts::permission::EvaluationScope,
    rules: &[crate::contracts::permission_rules::RuleSpec],
) -> PermissionRulesUpdatedProperties {
    use crate::contracts::permission::DecisionVote;
    let mut event = PermissionRulesUpdatedProperties {
        timestamp: event_timestamp(),
        session_id: scope.session.clone(),
        allow_rules: BTreeMap::new(),
        deny_rules: BTreeMap::new(),
        ask_rules: BTreeMap::new(),
    };
    for rule in rules {
        let target = match rule.behavior {
            DecisionVote::Allow => &mut event.allow_rules,
            DecisionVote::Deny => &mut event.deny_rules,
            DecisionVote::Ask => &mut event.ask_rules,
            _ => continue,
        };
        target
            .entry(source_name(rule.source).to_owned())
            .or_default()
            .push(rule_to_string(rule));
    }
    event
}

/// 把一条规则还原成配置里的写法。
pub fn rule_to_string(rule: &crate::contracts::permission_rules::RuleSpec) -> String {
    let parameter = |key: &str| {
        rule.parameters
            .get(key)
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default()
            .to_owned()
    };
    match rule.matcher_id.as_str() {
        "tool_name_equals" => parameter("name"),
        "command_content" | "file_path_content" => {
            format!("{}({})", parameter("tool"), parameter("pattern"))
        }
        _ => rule.id.clone(),
    }
}

fn source_name(source: crate::contracts::permission_rules::PermissionRuleSource) -> &'static str {
    use crate::contracts::permission_rules::PermissionRuleSource as S;
    match source {
        S::UserSettings => "userSettings",
        S::AdditionalSettings => "additionalSettings",
        S::ProjectSettings => "projectSettings",
        S::LocalSettings => "localSettings",
        S::FlagSettings => "flagSettings",
        S::CliArg => "cliArg",
        S::Command => "command",
        S::Session => "session",
        S::Builtin => "builtin",
    }
}
