//! 把审批插件内部的状态事实转换成对外的权限通知事件。
use permission_approval_contracts::permission_approval::*;
use permission_approval_contracts::services::permission::events::*;
use std::collections::BTreeMap;

fn strings(value: Option<&serde_json::Value>) -> Vec<String> {
    value
        .and_then(serde_json::Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| item.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

fn replied(view: &AskRequestView, reply: &str, effective: &str) -> PermissionRepliedProperties {
    PermissionRepliedProperties {
        timestamp: event_timestamp(),
        session_id: view.scope.session.clone().unwrap_or_default(),
        request_id: view.id.clone(),
        reply: reply.to_owned(),
        effective_reply: effective.to_owned(),
    }
}

fn reply_name(choice: Option<ReplyChoice>) -> &'static str {
    match choice {
        Some(ReplyChoice::Once) => "once",
        Some(ReplyChoice::Always) => "always",
        Some(ReplyChoice::Reject) | None => "reject",
    }
}

/// 一条对外通知事件。
#[derive(Clone, Debug, PartialEq)]
pub enum PermissionEvent {
    /// 权限请求已发出。
    Asked(Box<PermissionAskedProperties>),
    /// 权限请求已回复。
    Replied(PermissionRepliedProperties),
    /// 权限请求等待超时。
    Timeout(PermissionTimeoutProperties),
}

/// 把审批状态事实转换成对外事件。超时先发 `permission.timeout`，再发 `permission.replied(reject)`；
/// 取消（会话中止、级联拒绝）按拒绝回复通知。
pub fn permission_events_for(event: &ApprovalEvent) -> Vec<PermissionEvent> {
    let mut events = Vec::new();
    match event {
        ApprovalEvent::Asked(view) => {
            let details = &view.presentation.details;
            let tool = details.get("tool_call").cloned();
            // Agent 信息由发起方随请求提供，只有子代理或团队成员的请求才有。
            let agent = details.get("agent");
            let agent_field = |key: &str| {
                agent
                    .and_then(|a| a.get(key))
                    .and_then(serde_json::Value::as_str)
                    .map(str::to_owned)
            };
            let mut metadata = details.clone();
            // 约定的元数据字段：是否危险操作、被阻止的路径、虚拟工具名。
            if let Some(metadata) = metadata.as_object_mut() {
                metadata.insert("is_danger".into(), serde_json::Value::Bool(false));
                metadata.insert("blocked_path".into(), serde_json::Value::Null);
                metadata.insert("virtual_tool".into(), serde_json::Value::Null);
            }
            let permission = details
                .get("tool")
                .and_then(serde_json::Value::as_str)
                .unwrap_or(&view.correlation.category)
                .to_owned();
            events.push(PermissionEvent::Asked(Box::new(
                PermissionAskedProperties {
                    timestamp: event_timestamp(),
                    id: view.id.clone(),
                    session_id: view.scope.session.clone().unwrap_or_default(),
                    permission,
                    patterns: strings(details.get("patterns")),
                    permission_suggestions: details
                        .get("permission_suggestions")
                        .and_then(serde_json::Value::as_array)
                        .cloned()
                        .unwrap_or_default(),
                    metadata,
                    always: strings(details.get("always")),
                    tool,
                    agent_id: agent_field("id"),
                    agent_name: agent_field("name"),
                    agent_color: agent_field("color"),
                },
            )));
        }
        ApprovalEvent::Resolved(view) => match view.state {
            AskState::Expired => {
                events.push(PermissionEvent::Timeout(PermissionTimeoutProperties {
                    timestamp: event_timestamp(),
                    session_id: view.scope.session.clone().unwrap_or_default(),
                    request_id: view.id.clone(),
                    reason: "permission wait timed out (no reply, no abort)".into(),
                }));
                events.push(PermissionEvent::Replied(replied(view, "reject", "reject")));
            }
            AskState::Approved => events.push(PermissionEvent::Replied(replied(
                view,
                reply_name(view.requested_reply),
                reply_name(view.effective_reply.or(view.requested_reply)),
            ))),
            AskState::Rejected | AskState::Cancelled => {
                events.push(PermissionEvent::Replied(replied(view, "reject", "reject")));
            }
            AskState::Pending => {}
        },
        ApprovalEvent::EffectResolved(_) => {}
    }
    events
}

/// 把一条规则还原成配置里的写法。
pub fn rule_to_string(rule: &permission_approval_contracts::permission_rules::RuleSpec) -> String {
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

fn source_name(
    source: permission_approval_contracts::permission_rules::PermissionRuleSource,
) -> &'static str {
    use permission_approval_contracts::permission_rules::PermissionRuleSource as S;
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

/// 根据一批规则生成 `permission.rules_updated` 事件的内容，规则按来源分组。
pub fn rules_updated_event(
    rules: &[permission_approval_contracts::permission_rules::RuleSpec],
) -> PermissionRulesUpdatedProperties {
    use permission_approval_contracts::permission::DecisionVote;
    let mut event = PermissionRulesUpdatedProperties {
        timestamp: event_timestamp(),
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
