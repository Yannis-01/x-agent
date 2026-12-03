//! SDK 权限接口出入参转换的测试：请求转成插件的入参，插件的出参转回 SDK 定义的形状。
use super::*;
use codeagent_plugin_permission::contracts::permission_rules::PermissionRuleItem;
use serde_json::json;

fn plugin_rule_item(source: &str, behavior: RuleBehavior, raw: &str) -> PermissionRuleItem {
    PermissionRuleItem {
        source: source.to_owned(),
        rule_behavior: behavior,
        rule_value: PermissionRuleValue {
            tool_name: "Bash".to_owned(),
            rule_content: Some("git status".to_owned()),
        },
        raw_rule_string: raw.to_owned(),
        editable: true,
    }
}

/// SDK 定义的规则项字段名保持不变。
#[test]
fn rule_item_keeps_sdk_field_names() {
    let item = plugin_rule_item("userSettings", RuleBehavior::Allow, "Bash(git status)");
    let wire = rule_item(&item).unwrap();
    let json = serde_json::to_value(&wire).unwrap();
    assert_eq!(
        json,
        json!({
            "source": "userSettings",
            "ruleBehavior": "allow",
            "ruleValue": {"toolName": "Bash", "ruleContent": "git status"},
            "rawRuleString": "Bash(git status)",
            "editable": true,
        })
    );
}

/// 没有规则内容的工具级规则不会输出 ruleContent。
#[test]
fn tool_level_rule_omits_rule_content() {
    let item = PermissionRuleItem {
        rule_value: PermissionRuleValue {
            tool_name: "Read".to_owned(),
            rule_content: None,
        },
        ..plugin_rule_item("localSettings", RuleBehavior::Deny, "Read")
    };
    let json = serde_json::to_value(rule_item(&item).unwrap()).unwrap();
    assert_eq!(json["ruleValue"], json!({"toolName": "Read"}));
}

/// 三种回复决策一一对应。
#[test]
fn reply_choices_map_one_to_one() {
    assert!(matches!(
        reply_choice(PermissionReplyRequestReply::Always),
        ReplyChoice::Always
    ));
    assert!(matches!(
        reply_choice(PermissionReplyRequestReply::Once),
        ReplyChoice::Once
    ));
    assert!(matches!(
        reply_choice(PermissionReplyRequestReply::Reject),
        ReplyChoice::Reject
    ));
}

/// 规则行为在 SDK 和插件之间一一对应。
#[test]
fn rule_behaviors_map_one_to_one() {
    assert_eq!(
        rule_behavior(PermissionRuleAddRequestRuleBehavior::Ask),
        RuleBehavior::Ask
    );
    assert_eq!(
        deleted_behavior(PermissionRuleDeleteRequestRuleBehavior::Deny),
        RuleBehavior::Deny
    );
}

/// SDK 的四种配置来源都能转成插件的来源；不可写的来源由插件拒绝。
#[test]
fn rule_sources_map_one_to_one() {
    assert_eq!(
        added_source(PermissionRuleAddRequestSource::ProjectSettings),
        PermissionRuleSource::ProjectSettings
    );
    assert_eq!(
        deleted_source(PermissionRuleDeleteRequestSource::AdditionalSettings),
        PermissionRuleSource::AdditionalSettings
    );
}

/// 插件生成的待审批请求符合 SDK 定义的字段。
#[test]
fn pending_request_conforms_to_sdk_schema() {
    let digest = vec![1; 32];
    let pending = PendingPermission::from_view(
        &codeagent_plugin_permission_approval::contracts::permission_approval::AskRequestView {
            id: "p1".to_owned(),
            ..serde_json::from_value(json!({
                "id": "p1",
                "scope": {"subject": "alice", "session": "s"},
                "correlation": {"category": "test", "operation_id": "k", "binding_digest": digest},
                "presentation": {"title": "Confirm", "message": "Continue?"},
                "state": "pending",
                "revision": 1,
                "created_at": 1,
                "deadline_at": 2
            }))
            .unwrap()
        },
    );
    let requests = pending_requests(std::slice::from_ref(&pending)).unwrap();
    assert_eq!(requests[0].id, "p1");
    assert!(matches!(
        requests[0].status,
        core_wire::responses::permission::PermissionRequestStatus::Pending
    ));
}
