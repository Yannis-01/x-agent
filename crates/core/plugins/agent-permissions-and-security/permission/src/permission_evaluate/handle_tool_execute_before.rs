//! 监听工具运行时的 tool.execute.before：把一次工具调用转成权限判断请求，
//! 再把判断结果转成工具运行时的执行前决定（允许、拒绝、询问）。
use crate::contracts::permission::{
    EvaluationScope, FrozenToolCall, PermissionDecision, PermissionError, PermissionFuture,
};
use crate::permission_evaluate::EvaluatePermission;
use permission_contracts::{PlanModeExitDecision, PlanModeExitEvent, PlanModeExitRequest};
use serde_json::{Value, json};
use tool_execution_contracts::{PreToolDecision, ToolPolicyInput};

use super::plan_mode_tools::{EXIT_PLAN_MODE, is_plan_mode_tool};

/// 这个工具是否免于权限审批。
///
/// plan 模式的两个工具由权限插件自己提供，执行前不经过权限判断。
/// 其他工具的豁免由工具插件向豁免登记表声明，见 [EvaluatePermission::is_tool_exempt]。
pub(crate) fn is_exempt_from_permission(name: &str) -> bool {
    is_plan_mode_tool(name)
}

/// 退出 plan 模式之前的拦截结论：没有监听器时直接退出；有监听器时取 waterfall 的最终结论。
/// 派发失败按允许退出处理，拦截方失效不应把会话锁死在 plan 模式。
pub async fn plan_mode_exit_decision(
    context: Option<&cordis_plugin_sdk::Context>,
    session: &str,
) -> PreToolDecision {
    let Some(context) = context else {
        return PreToolDecision::Allow;
    };
    let args = PlanModeExitRequest {
        session: session.to_owned(),
        decision: PlanModeExitDecision::Allow,
    };
    let has_listener = matches!(
        context.dispatch::<PlanModeExitEvent>(
            cordis_plugin_sdk::EventRouting::Broadcast,
            args.clone(),
            cordis_plugin_sdk::DispatchMode::Waterfall,
        ),
        Ok(dispatch) if !dispatch.is_empty()
    );
    if !has_listener {
        return PreToolDecision::Allow;
    }
    match context
        .waterfall::<PlanModeExitEvent, _, _>(args, |args| async move {
            Ok::<_, cordis_plugin_sdk::CallbackError>(args.decision)
        })
        .await
    {
        Ok(PlanModeExitDecision::Allow) => PreToolDecision::Allow,
        Ok(PlanModeExitDecision::Ask(reason)) => PreToolDecision::Ask { reason },
        Ok(PlanModeExitDecision::Deny(reason)) => PreToolDecision::Deny {
            reason,
            code: Some("plan_mode_exit_denied".to_owned()),
        },
        Err(_) => PreToolDecision::Allow,
    }
}

/// 把工具运行时给出的调用资料转成权限判断使用的请求。
pub fn tool_call_from_policy(input: &ToolPolicyInput) -> FrozenToolCall {
    let call = input.call();
    let origin = input.origin();
    let session = input.caller().session_id().to_string();
    // 是否只读和目标路径只能来自工具注册时的声明：先清掉模型输入里的同名字段，再填入声明的值。
    // 权限判断看到的是改写后的入参：PreToolUse 的 rewrite waterfall 先于 before 阶段结束。
    let mut arguments = input
        .effective_arguments()
        .as_object()
        .cloned()
        .unwrap_or_default();
    arguments.insert("call_id".into(), json!(call.call_id.as_str()));
    arguments.insert("isReadOnly".into(), json!(input.is_read_only()));
    arguments.remove("resolvedFilePath");
    if let Some(path) = input.subject_path() {
        arguments.insert("resolvedFilePath".into(), json!(path));
    }
    FrozenToolCall {
        scope: EvaluationScope {
            subject: origin.subject_id().to_string(),
            workspace: origin.workspace_id().map(|id| id.to_string()),
            session,
            run: origin.run_id().map(str::to_owned),
        },
        turn_id: origin
            .turn_id()
            .map(|id| id.to_string())
            .unwrap_or_default(),
        tool_use_id: call.call_id.as_str().to_owned(),
        tool_name: call.name.as_str().to_owned(),
        // 工具运行时的调用资料里没有工具版本，先记为未知。
        tool_version: "unknown".into(),
        input: Value::Object(arguments),
    }
}

/// 把权限判断的结果转成工具运行时的执行前决定。
pub fn pre_tool_decision(decision: &PermissionDecision) -> PreToolDecision {
    match decision {
        PermissionDecision::Allow { .. } => PreToolDecision::Allow,
        PermissionDecision::Deny { reasons, code } => PreToolDecision::Deny {
            reason: reasons.join("；"),
            code: code.clone(),
        },
        PermissionDecision::Ask(details) => PreToolDecision::Ask {
            reason: if details.reasons.is_empty() {
                details.message.clone()
            } else {
                details.reasons.join("；")
            },
        },
    }
}

/// 合并两个执行前结论，取更严格的一个：拒绝优先于询问，询问优先于允许。
/// 两个都是询问且原因不同时，把两个原因都保留。
pub fn stricter(left: PreToolDecision, right: PreToolDecision) -> PreToolDecision {
    match (left, right) {
        (decision @ PreToolDecision::Deny { .. }, _)
        | (_, decision @ PreToolDecision::Deny { .. }) => decision,
        (deferred @ PreToolDecision::Deferred { .. }, _)
        | (_, deferred @ PreToolDecision::Deferred { .. }) => deferred,
        (PreToolDecision::Ask { reason: left }, PreToolDecision::Ask { reason: right }) => {
            PreToolDecision::Ask {
                reason: if left == right {
                    left
                } else {
                    format!("{left}\n{right}")
                },
            }
        }
        (decision @ PreToolDecision::Ask { .. }, _)
        | (_, decision @ PreToolDecision::Ask { .. }) => decision,
        _ => PreToolDecision::Allow,
    }
}

/// 处理一次执行前事件：返回允许、拒绝，或者要求工具运行时发起询问。
pub async fn handle_tool_execute_before(
    evaluate: &EvaluatePermission,
    input: &ToolPolicyInput,
) -> Result<PreToolDecision, PermissionError> {
    let call = input.call();
    agent_telemetry::event!(
        Info,
        "permission_evaluation_triggered",
        session_id = input.caller().session_id(),
        optional_turn_id = input.origin().turn_id().map(|id| id.as_str()),
        call_id = call.call_id.as_str(),
    );
    tracing::info!(
        target: crate::LOG_TARGET,
        event = "tool.execute.before",
        session_id = %input.caller().session_id(),
        turn_id = input.origin().turn_id().map(|id| id.as_str()),
        call_id = %call.call_id.as_str(),
        tool_name = %call.name.as_str(),
        "permission_evaluation_triggered"
    );
    // plan 模式的两个工具由权限插件自己提供，交互式问答工具本身就是用户作答的通道：
    // 执行前都不经过权限判断，否则提问登记会被推迟到审批之后。
    // 退出 plan 模式先经过 permission.plan_mode.exit：没有监听器时直接退出；监听器要求确认时
    // 转成询问，由工具运行时发起审批，批准后才执行退出。进入 plan 模式和问答工具保持直接允许。
    if call.name.as_str() == EXIT_PLAN_MODE {
        return Ok(plan_mode_exit_decision(
            evaluate.plan_exit_context(),
            input.caller().session_id().as_str(),
        )
        .await);
    }
    if is_exempt_from_permission(call.name.as_str()) {
        return Ok(PreToolDecision::Allow);
    }
    // 工具插件在装配时登记豁免：命中则跳过权限判断，不进入四层编排，也不触发结论改写。
    if evaluate.is_tool_exempt(input.registration().source(), call.name.as_str()) {
        return Ok(PreToolDecision::Allow);
    }
    let summary = match evaluate
        .evaluate_permission_with_source(tool_call_from_policy(input))
        .await
    {
        Ok(summary) => summary,
        Err(error) => {
            agent_telemetry::event!(
                Error,
                "permission_evaluation_failed",
                session_id = input.caller().session_id(),
                optional_turn_id = input.origin().turn_id().map(|id| id.as_str()),
                call_id = call.call_id.as_str(),
                error_type = permission_error_type(&error),
            );
            tracing::error!(
                target: crate::LOG_TARGET,
                session_id = %input.caller().session_id(),
                turn_id = input.origin().turn_id().map(|id| id.as_str()),
                call_id = %call.call_id.as_str(),
                tool_name = %call.name.as_str(),
                error.type = permission_error_type(&error),
                "permission_evaluation_failed"
            );
            return Err(error);
        }
    };
    agent_telemetry::event!(
        Info,
        "permission_decided",
        session_id = input.caller().session_id(),
        optional_turn_id = input.origin().turn_id().map(|id| id.as_str()),
        call_id = call.call_id.as_str(),
    );
    tracing::info!(
        target: crate::LOG_TARGET,
        session_id = %input.caller().session_id(),
        turn_id = input.origin().turn_id().map(|id| id.as_str()),
        call_id = %call.call_id.as_str(),
        tool_name = %call.name.as_str(),
        decision = %decision_name(&summary.decision),
        original_decision = %decision_name(&summary.original_decision),
        rewritten = (summary.decision != summary.original_decision),
        mode_id = %summary.mode_id,
        decided_by = summary.source.name(),
        rule_vote = ?summary.rule_vote,
        "permission_decided"
    );
    let decision = summary.decision;
    Ok(pre_tool_decision(&decision))
}

fn permission_error_type(error: &PermissionError) -> &'static str {
    match error {
        PermissionError::InvalidRequest(_) => "invalid_request",
        PermissionError::ModeUnavailable(_) => "mode_unavailable",
        PermissionError::ModeStateIncompatible => "mode_state_incompatible",
        PermissionError::StateConflict => "state_conflict",
        PermissionError::IdempotencyConflict => "idempotency_conflict",
        PermissionError::PolicyUnavailable(_) => "policy_unavailable",
        PermissionError::SessionNotFound => "session_not_found",
        PermissionError::RuleNotFound(_) => "rule_not_found",
        PermissionError::DirectoryNotFound(_) => "directory_not_found",
        PermissionError::DirectoryNotRemovable(_, _) => "directory_not_removable",
        PermissionError::EmptyDirectoryPath => "empty_directory_path",
        PermissionError::DirectoryPathNotFound(_) => "directory_path_not_found",
        PermissionError::NotADirectory(_) => "not_a_directory",
        PermissionError::DirectoryAlreadyInWorkingDirectory(..) => {
            "directory_already_in_working_directory"
        }
        PermissionError::MatcherUnavailable(_) => "matcher_unavailable",
        PermissionError::MatcherIncompatible => "matcher_incompatible",
        PermissionError::RevisionConflict => "revision_conflict",
        PermissionError::StoreFailure(_) => "store_failure",
    }
}

fn decision_name(decision: &PermissionDecision) -> &'static str {
    match decision {
        PermissionDecision::Allow { .. } => "allow",
        PermissionDecision::Deny { .. } => "deny",
        PermissionDecision::Ask(_) => "ask",
    }
}

/// 处理函数的 Future 类型，便于事件监听器使用。
#[allow(dead_code)]
pub type ToolBeforeOutcome<'a> = PermissionFuture<'a, PreToolDecision>;
