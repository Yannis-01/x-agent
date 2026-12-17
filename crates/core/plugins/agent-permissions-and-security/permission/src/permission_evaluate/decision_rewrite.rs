//! 把权限插件的原始结论交给 `permission.evaluate.decision` 事件的监听器改写。
use crate::contracts::permission::{FrozenToolCall, PermissionDecision};
use permission_contracts::{
    DecisionRewriteCall, DecisionRewriteValue, PermissionDecisionRewriteEvent,
    PermissionDecisionRewriteRequest,
};

/// 把权限插件内部的调用资料转成事件参数。
pub fn rewrite_call(call: &FrozenToolCall) -> DecisionRewriteCall {
    DecisionRewriteCall {
        subject: call.scope.subject.clone(),
        workspace: call.scope.workspace.clone(),
        session: call.scope.session.clone(),
        run: call.scope.run.clone(),
        turn_id: call.turn_id.clone(),
        tool_use_id: call.tool_use_id.clone(),
        tool_name: call.tool_name.clone(),
        tool_version: call.tool_version.clone(),
        input: call.input.clone(),
    }
}

/// 把权限插件内部的结论转成事件参数。
pub fn rewrite_value(decision: &PermissionDecision) -> DecisionRewriteValue {
    match decision {
        PermissionDecision::Allow { reasons } => DecisionRewriteValue::Allow {
            reasons: reasons.clone(),
        },
        PermissionDecision::Deny { reasons, code } => DecisionRewriteValue::Deny {
            reasons: reasons.clone(),
            code: code.clone(),
        },
        PermissionDecision::Ask(details) => DecisionRewriteValue::Ask {
            title: details.title.clone(),
            message: details.message.clone(),
            details: details.details.clone(),
            reasons: details.reasons.clone(),
        },
    }
}

/// 把事件返回的结论转回权限插件内部的结论。
pub fn restore_decision(value: DecisionRewriteValue) -> PermissionDecision {
    match value {
        DecisionRewriteValue::Allow { reasons } => PermissionDecision::Allow { reasons },
        DecisionRewriteValue::Deny { reasons, code } => PermissionDecision::Deny { reasons, code },
        DecisionRewriteValue::Ask {
            title,
            message,
            details,
            reasons,
        } => PermissionDecision::Ask(crate::contracts::permission::AskDetails {
            title,
            message,
            details,
            reasons,
        }),
    }
}

/// 派发改写事件；没有监听器或监听器原样返回时，结论不变。
pub async fn rewrite(
    context: &cordis_plugin_sdk::Context,
    call: &FrozenToolCall,
    decision: &PermissionDecision,
) -> Result<PermissionDecision, cordis_plugin_sdk::DispatchError> {
    let request =
        PermissionDecisionRewriteRequest::new(rewrite_call(call), rewrite_value(decision));
    let decision = context
        .with_event_routing(cordis_plugin_sdk::EventRouting::Broadcast)
        .waterfall::<PermissionDecisionRewriteEvent, _, _>(request, |request| async move {
            Ok(request.decision().clone())
        })
        .await?;
    Ok(restore_decision(decision))
}
