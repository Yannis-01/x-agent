//! 把审批插件内部的审批事实转换成带统一外层的权限通知事件。
//!
//! 审批存储的三种事实分别对应三类事件：新请求、首次终态、长期授权结束。请求到期时先发到期事件，
//! 再发终态事件；取消（会话中止、级联拒绝）作为终态通知，不当作用户拒绝。
use crate::contracts::permission_approval::*;
use permission_contracts::events::{
    EventEnvelope, PermissionEffectOutcome, PermissionReply, PermissionRequestAsked,
    PermissionRequestAskedProperties, PermissionRequestEffectResolved,
    PermissionRequestEffectResolvedProperties, PermissionRequestOutcome, PermissionRequestResolved,
    PermissionRequestResolvedProperties, PermissionRequestTimedOut,
    PermissionRequestTimedOutProperties,
};

/// 一条权限通知事件，已经带好统一外层。
#[derive(Clone, Debug, PartialEq)]
pub enum PermissionEvent {
    /// 一条审批请求已创建，等待用户回复。
    Asked(EventEnvelope<PermissionRequestAskedProperties>),
    /// 审批请求等待回复已到期。
    TimedOut(EventEnvelope<PermissionRequestTimedOutProperties>),
    /// 审批请求到达终态。
    Resolved(EventEnvelope<PermissionRequestResolvedProperties>),
    /// 用户选择“始终允许”后，长期授权有了结果。
    EffectResolved(EventEnvelope<PermissionRequestEffectResolvedProperties>),
}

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

/// 读取展示详情里的非空字符串字段。
fn text<'a>(value: Option<&'a serde_json::Value>, key: &str) -> Option<&'a str> {
    value
        .and_then(|value| value.get(key))
        .and_then(serde_json::Value::as_str)
        .filter(|text| !text.is_empty())
}

fn reply(choice: Option<ReplyChoice>) -> Option<PermissionReply> {
    match choice {
        Some(ReplyChoice::Once) => Some(PermissionReply::Once),
        Some(ReplyChoice::Always) => Some(PermissionReply::Always),
        Some(ReplyChoice::Reject) => Some(PermissionReply::Reject),
        None => None,
    }
}

fn asked(view: &AskRequestView) -> EventEnvelope<PermissionRequestAskedProperties> {
    let details = &view.presentation.details;
    let tool_call = details.get("tool_call");
    codeagent_plugin_permission::event_envelope::envelope::<PermissionRequestAsked>(
        view.scope.session.as_deref(),
        view.scope.workspace.as_deref(),
        PermissionRequestAskedProperties {
            request_id: view.id.clone(),
            tool: text(Some(details), "tool")
                .unwrap_or(&view.correlation.category)
                .to_owned(),
            // SDK 要求工具参数是对象；展示详情里的参数不是对象时使用空对象。
            input: details
                .get("arguments")
                .and_then(serde_json::Value::as_object)
                .cloned()
                .unwrap_or_default(),
            extras: view.extras.clone(),
            patterns: strings(details.get("patterns")),
            always: strings(details.get("always")),
            call_id: text(tool_call, "callID")
                .or_else(|| text(Some(details), "call_id"))
                .map(str::to_owned),
            identity: view.identity.clone(),
            message_id: text(tool_call, "messageID")
                .or_else(|| text(Some(details), "message_id"))
                .map(str::to_owned),
        },
    )
}

fn resolved(
    view: &AskRequestView,
    outcome: PermissionRequestOutcome,
    reply: Option<PermissionReply>,
) -> EventEnvelope<PermissionRequestResolvedProperties> {
    codeagent_plugin_permission::event_envelope::envelope::<PermissionRequestResolved>(
        view.scope.session.as_deref(),
        view.scope.workspace.as_deref(),
        PermissionRequestResolvedProperties {
            request_id: view.id.clone(),
            outcome,
            reply,
            extras: view.extras.clone(),
            revision: view.revision,
            identity: view.identity.clone(),
        },
    )
}

/// 把审批事实转换成权限通知事件。
pub fn permission_events_for(event: &ApprovalEvent) -> Vec<PermissionEvent> {
    let mut events = Vec::new();
    match event {
        ApprovalEvent::Asked(view) => {
            events.push(PermissionEvent::Asked(asked(view)));
        }
        ApprovalEvent::Resolved(view) => match view.state {
            AskState::Expired => {
                events.push(PermissionEvent::TimedOut(
                    codeagent_plugin_permission::event_envelope::envelope::<
                        PermissionRequestTimedOut,
                    >(
                        view.scope.session.as_deref(),
                        view.scope.workspace.as_deref(),
                        PermissionRequestTimedOutProperties {
                            request_id: view.id.clone(),
                            reason: "permission wait timed out (no reply, no abort)".into(),
                            identity: view.identity.clone(),
                            extras: view.extras.clone(),
                        },
                    ),
                ));
                events.push(PermissionEvent::Resolved(resolved(
                    view,
                    PermissionRequestOutcome::Expired,
                    None,
                )));
            }
            AskState::Approved => events.push(PermissionEvent::Resolved(resolved(
                view,
                PermissionRequestOutcome::Approved,
                reply(view.requested_reply),
            ))),
            AskState::Rejected => events.push(PermissionEvent::Resolved(resolved(
                view,
                PermissionRequestOutcome::Rejected,
                Some(PermissionReply::Reject),
            ))),
            AskState::Cancelled => events.push(PermissionEvent::Resolved(resolved(
                view,
                PermissionRequestOutcome::Cancelled,
                None,
            ))),
            AskState::Pending => {}
        },
        ApprovalEvent::EffectResolved(view) => {
            let (outcome, reason) = match &view.effect_state {
                AlwaysEffectState::Applied { .. } => (PermissionEffectOutcome::Applied, None),
                AlwaysEffectState::NotApplied { reason } => {
                    (PermissionEffectOutcome::NotApplied, Some(reason.clone()))
                }
                AlwaysEffectState::OutcomeUnknown { reason } => (
                    PermissionEffectOutcome::OutcomeUnknown,
                    Some(reason.clone()),
                ),
                AlwaysEffectState::NotRequested | AlwaysEffectState::Pending => return events,
            };
            events.push(PermissionEvent::EffectResolved(
                codeagent_plugin_permission::event_envelope::envelope::<
                    PermissionRequestEffectResolved,
                >(
                    view.scope.session.as_deref(),
                    view.scope.workspace.as_deref(),
                    PermissionRequestEffectResolvedProperties {
                        request_id: view.id.clone(),
                        outcome,
                        effective_reply: reply(view.effective_reply),
                        reason,
                        extras: view.extras.clone(),
                        revision: view.revision,
                        identity: view.identity.clone(),
                    },
                ),
            ));
        }
    }
    events
}
