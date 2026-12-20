//! SDK 权限接口出入参转换的测试：请求转成插件的入参，插件的出参转回 SDK 定义的形状。
use super::*;
use crate::contracts::permission_approval::{
    AlwaysEffectState, AskCorrelation, AskPresentation, AskRequestView, AskScope, AskState,
    PermissionExplanation,
};
use codeagent_plugin_permission::contracts::permission::AdditionalDirectorySource;
use codeagent_plugin_permission::contracts::permission_rules::PermissionRuleItem;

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
        serde_json::json!({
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
    assert_eq!(json["ruleValue"], serde_json::json!({"toolName": "Read"}));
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

/// SDK HTTP 接口的规则来源里没有会话：外部请求无法表达会话规则，会话规则只供插件之间调用。
#[test]
fn sdk_rule_requests_cannot_express_the_session_source() {
    assert!(
        serde_json::from_value::<PermissionRuleAddRequestSource>(serde_json::json!("session"))
            .is_err()
    );
    assert!(
        serde_json::from_value::<PermissionRuleDeleteRequestSource>(serde_json::json!("session"))
            .is_err()
    );
    assert!(
        serde_json::from_value::<PermissionRuleAddRequestSource>(serde_json::json!("userSettings"))
            .is_ok()
    );
}

/// SDK 定义的额外工作目录列表：每个目录带路径和来源，来源使用接口里的名称。
#[test]
fn working_directory_list_keeps_paths_and_sources() {
    use codeagent_plugin_permission::contracts::permission::AdditionalDirectory;
    let directories = [
        AdditionalDirectory {
            path: std::path::PathBuf::from("/extra/first"),
            source: AdditionalDirectorySource::Session,
        },
        AdditionalDirectory {
            path: std::path::PathBuf::from("/extra/second"),
            source: AdditionalDirectorySource::UserSettings,
        },
    ];
    let json = serde_json::to_value(working_directory_list(&directories)).unwrap();
    assert_eq!(
        json,
        serde_json::json!({
            "directories": [
                {"path": "/extra/first", "source": "session"},
                {"path": "/extra/second", "source": "userSettings"},
            ]
        })
    );
}

/// 插件生成的待审批请求符合 SDK 定义的字段。
#[test]
fn pending_request_conforms_to_sdk_schema() {
    let pending = PendingPermission::from_view(&AskRequestView {
        id: "p1".to_owned(),
        scope: AskScope {
            subject: "alice".to_owned(),
            workspace: None,
            session: Some("s".to_owned()),
            directory: None,
        },
        correlation: AskCorrelation {
            category: "test".to_owned(),
            operation_id: "k".to_owned(),
            binding_digest: [1; 32],
        },
        presentation: AskPresentation {
            title: "Confirm".to_owned(),
            message: "Continue?".to_owned(),
            details: serde_json::Value::Null,
        },
        state: AskState::Pending,
        revision: 1,
        created_at: 1,
        deadline_at: 2,
        terminal_at: None,
        completed_at: None,
        allowed_replies: vec![ReplyChoice::Once, ReplyChoice::Reject],
        requested_reply: None,
        reply_message: None,
        effective_reply: None,
        was_downgraded: false,
        effect_state: AlwaysEffectState::NotRequested,
        cancelled_by: None,
        notes: Vec::new(),
        identity: None,
        extras: Default::default(),
    });
    let items = std::slice::from_ref(&pending);
    assert!(pending_requests(items, Some("other")).unwrap().is_empty());
    assert_eq!(pending_requests(items, Some("s")).unwrap().len(), 1);
    let requests = pending_requests(items, None).unwrap();
    assert_eq!(requests[0]["id"], "p1");
    assert_eq!(requests[0]["status"], "pending");
}

/// 列表项携带与 asked 事件一致的 extras；SDK 契约没有该字段时也不丢失。
#[test]
fn pending_request_carries_extras() {
    let view = AskRequestView {
        id: "p1".to_owned(),
        scope: AskScope {
            subject: "alice".to_owned(),
            workspace: None,
            session: Some("s".to_owned()),
            directory: None,
        },
        correlation: AskCorrelation {
            category: "test".to_owned(),
            operation_id: "k".to_owned(),
            binding_digest: [1; 32],
        },
        presentation: AskPresentation {
            title: "Confirm".to_owned(),
            message: "Continue?".to_owned(),
            details: serde_json::Value::Null,
        },
        state: AskState::Pending,
        revision: 1,
        created_at: 1,
        deadline_at: 2,
        terminal_at: None,
        completed_at: None,
        allowed_replies: vec![ReplyChoice::Once, ReplyChoice::Reject],
        requested_reply: None,
        reply_message: None,
        effective_reply: None,
        was_downgraded: false,
        effect_state: AlwaysEffectState::NotRequested,
        cancelled_by: None,
        notes: Vec::new(),
        identity: None,
        extras: [("subagent".to_owned(), serde_json::json!({ "team": "blue" }))]
            .into_iter()
            .collect(),
    };
    let pending = PendingPermission::from_view(&view);
    let requests = pending_requests(std::slice::from_ref(&pending), None).unwrap();
    assert_eq!(requests[0]["extras"]["subagent"]["team"], "blue");
}

/// 列表项的身份字段优先取 `details.agent`，缺失时回退到 `extras.agent`。
#[test]
fn pending_request_falls_back_to_extras_agent() {
    let view = AskRequestView {
        id: "p1".to_owned(),
        scope: AskScope {
            subject: "alice".to_owned(),
            workspace: None,
            session: Some("s".to_owned()),
            directory: None,
        },
        correlation: AskCorrelation {
            category: "test".to_owned(),
            operation_id: "k".to_owned(),
            binding_digest: [1; 32],
        },
        presentation: AskPresentation {
            title: "Confirm".to_owned(),
            message: "Continue?".to_owned(),
            details: serde_json::Value::Null,
        },
        state: AskState::Pending,
        revision: 1,
        created_at: 1,
        deadline_at: 2,
        terminal_at: None,
        completed_at: None,
        allowed_replies: vec![ReplyChoice::Once, ReplyChoice::Reject],
        requested_reply: None,
        reply_message: None,
        effective_reply: None,
        was_downgraded: false,
        effect_state: AlwaysEffectState::NotRequested,
        cancelled_by: None,
        notes: Vec::new(),
        identity: None,
        extras: [(
            "agent".to_owned(),
            serde_json::json!({"id": "worker@team", "name": "Worker", "color": "blue"}),
        )]
        .into_iter()
        .collect(),
    };
    let pending = PendingPermission::from_view(&view);
    assert_eq!(pending.agent_id.as_deref(), Some("worker@team"));
    assert_eq!(pending.agent_name.as_deref(), Some("Worker"));
    assert_eq!(pending.agent_color.as_deref(), Some("blue"));
}

/// 错误响应体里的状态码与 HTTP 状态码一致，只有服务端错误才标记为可重试。
#[tokio::test]
async fn request_failed_body_matches_http_status() {
    for (status, retryable) in [(400u16, false), (404, false), (500, true)] {
        let response = request_failed(status, "detail").into_response();
        assert_eq!(response.status().as_u16(), status);
        let body = axum::body::to_bytes(response.into_body(), 4096)
            .await
            .unwrap();
        let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(json["status"], serde_json::json!(status));
        assert_eq!(json["retryable"], serde_json::json!(retryable));
    }
}

/// UT for the explain response shape.
/// # Brief
/// A generated explanation keeps the SDK field names; every failure reason has one fixed error
/// string and never carries an explanation.
#[test]
fn explain_response_follows_sdk_shape() {
    let ok = explain_response(PermissionExplainOutcome::Generated(PermissionExplanation {
        text: "runs git status".into(),
        risk: PermissionRisk::Medium,
        risk_desc: "reads the repository state".into(),
    }));
    assert_eq!(
        serde_json::to_value(&ok.0).unwrap(),
        serde_json::json!({
            "success": true,
            "explanation": {
                "text": "runs git status",
                "risk": "MEDIUM",
                "riskDesc": "reads the repository state",
            },
        })
    );
    for (failure, error) in [
        (
            PermissionExplainFailure::Disabled,
            "permission.explain.disabled",
        ),
        (
            PermissionExplainFailure::SettingsUnavailable,
            "permission.explain.settings_unavailable",
        ),
        (
            PermissionExplainFailure::RequestNotFound,
            "permission.explain.request_not_found",
        ),
        (
            PermissionExplainFailure::ApprovalUnavailable,
            "permission.explain.approval_unavailable",
        ),
        (
            PermissionExplainFailure::ModelUnavailable,
            "permission.explain.model_unavailable",
        ),
        (
            PermissionExplainFailure::ModelFailed,
            "permission.explain.model_failed",
        ),
        (
            PermissionExplainFailure::Timeout,
            "permission.explain.timeout",
        ),
        (
            PermissionExplainFailure::InvalidResponse,
            "permission.explain.invalid_response",
        ),
        (
            PermissionExplainFailure::Internal,
            "permission.explain.internal_error",
        ),
    ] {
        let failed = serde_json::to_value(
            explain_response(PermissionExplainOutcome::Unavailable(failure)).0,
        )
        .unwrap();
        assert_eq!(
            failed,
            serde_json::json!({"success": false, "error": error}),
            "{failure:?}"
        );
    }
}
