//! 模型发起的工具调用经 Tool Runtime 执行；工具清单由上下文模块提供，不在这里查询。
//!
//! 一个调用分两步：`prepare_tool` 校验调用并交给工具运行时，得到待执行的调用或已经
//! 确定的结果；`invoke_tool` 执行一个待执行的调用。何时执行由工具执行阶段按判定结果决定。

use super::{
    LoopContext, LoopEngine,
    tool_batch::{CallEffect, PreparedSlot},
};
use agent_runtime_contracts::execution_and_scheduling::{
    ToolFailureKind, ToolResult, ToolResultData,
};
use core_contracts::{AgentId, CallContext, RequestId, SubjectId, ToolCallId, TraceId};
use std::{collections::BTreeSet, sync::Arc, time::Duration};
use tool_execution_contracts::{
    ToolAccessPolicy, ToolAuthority, ToolCall, ToolCallContext, ToolExecutionMode,
    ToolExecutionState, ToolGateway, ToolInvocationResult, ToolName, ToolOutcome, ToolPreparation,
    ToolPreparedCall, ToolRuntimeError, ToolRuntimeService,
};

/// 单个工具调用的最长等待；Run 的取消令牌仍然是更高优先级的停止信号。
const TOOL_DEADLINE: Duration = Duration::from_secs(600);

/// 执行工具需要的运行时服务与宿主签发的权限域；任一缺失时内置工具之外全部拒绝。
struct ToolRuntimeAccess {
    service: cordis_plugin_sdk::ServiceRef<ToolRuntimeService>,
    authority: Arc<ToolAuthority>,
}

impl LoopEngine {
    /// 准备一次模型发起的工具调用：校验名称和策略，然后交给工具运行时。
    ///
    /// 返回待执行的调用，或者一个已经确定的结果。服务调用本身出错时返回 `None`：这只在
    /// 调用方的宿主上下文已经失效，或者工具运行时服务已经被撤下时发生。这时本轮后面的
    /// 调用也无法再通过这个服务取得结果，所以从这一个调用起，剩余的调用都记为不可用。
    ///
    /// 运行时后端对这一次调用返回不可用是另一种情况：运行时正常回答了，只是这次调用
    /// 没有得到执行。它只影响这一个调用，结果与其他准备错误一样转换，后面的调用照常准备。
    pub(super) async fn prepare_tool(
        &self,
        ctx: &LoopContext,
        id: &str,
        name: &str,
        input: &serde_json::Value,
        message_id: Option<&str>,
    ) -> Option<PreparedSlot<ToolPreparedCall>> {
        let Some(access) = self.tool_runtime() else {
            return Some(PreparedSlot::Settled(rejected(
                "unsupported tool",
                Some("runtime_unavailable"),
            )));
        };
        let tool_name = match ToolName::new(name) {
            Ok(tool_name) => tool_name,
            Err(_) => {
                return Some(PreparedSlot::Settled(rejected(
                    "invalid tool name",
                    Some("invalid_tool_name"),
                )));
            }
        };
        let Some(policy) = self.tool_access(ctx, &access.authority) else {
            return Some(PreparedSlot::Settled(rejected(
                "tool caller identity is invalid",
                Some("invalid_caller"),
            )));
        };
        if !policy.permits_name(&tool_name) {
            return Some(PreparedSlot::Settled(rejected(
                "tool is disabled by the tool policy",
                Some("policy_denied"),
            )));
        }
        let mut request = self.tool_request_context(ctx, message_id);
        if let Some(bridge) = &ctx.internal.approval
            && bridge.resume().is_some()
        {
            let Some(deadline) = bridge.resume_deadline() else {
                bridge.invalidate();
                return None;
            };
            request.deadline = request.deadline.min(deadline);
        }
        // Freeze the session's working directory before rewrite and approval. A
        // shared process may serve several checkouts at the same time.
        let directory = self
            .plugin_ctx
            .as_ref()
            .and_then(|plugin| super::session_append_invoke::session_service(plugin).ok())
            .and_then(|sessions| {
                sessions
                    .call(|service, _| service.api.get_cwd(&ctx.input.session_id))
                    .ok()
            })
            .and_then(Result::ok);
        let Some(path) = directory
            .as_deref()
            .filter(|path| path.is_absolute())
            .and_then(|path| path.to_str())
        else {
            return Some(PreparedSlot::Settled(rejected(
                "The session working directory is unavailable",
                Some("missing_workspace"),
            )));
        };
        request.workspace_id = Some(core_contracts::WorkspaceId::new(path.to_owned()));
        let call_context = match ToolCallContext::new(request, policy) {
            Ok(call_context) => call_context,
            Err(error) => {
                return Some(PreparedSlot::Settled(rejected(
                    &error.to_string(),
                    Some("invalid_call_context"),
                )));
            }
        };
        let call = ToolCall {
            call_id: ToolCallId::new(id),
            name: tool_name,
            arguments: input.clone(),
        };
        let approval = ctx.internal.approval.clone();
        let prepared = match access
            .service
            .call_async(move |service, _| async move {
                core_runtime_services::recovery::with_approval_bridge(
                    approval,
                    service.prepare(call, call_context),
                )
                .await
            })
            .await
        {
            Ok(Ok(preparation)) => preparation,
            // 运行时拒绝了这次准备：取消、超时、执行失败、不可用和其他拒绝各自结算，
            // 只影响这一个调用。
            Ok(Err(error)) => return Some(PreparedSlot::Settled(runtime_error_result(error))),
            // 服务调用本身出错：调用方的宿主上下文已经失效，或者服务已经被撤下。
            // 这不是单个调用的问题，本轮后面的调用也无法再通过这个服务取得结果。
            Err(_) => return None,
        };
        Some(match prepared {
            ToolPreparation::Ready(prepared) => PreparedSlot::Runnable {
                effect: self.call_effect(&access, &prepared),
                call: prepared,
            },
            ToolPreparation::Finished(result) => PreparedSlot::Settled(tool_result(&result)),
        })
    }

    /// 读取一个待执行调用的执行方式；查询出错时按必须独占执行处理。
    ///
    /// 查询出错不代表调用被拒绝：它沿用已有的准备凭据照常执行，只是不与其他调用同时执行。
    fn call_effect(&self, access: &ToolRuntimeAccess, prepared: &ToolPreparedCall) -> CallEffect {
        let query = access
            .service
            .call(|service, _| service.execution_mode(prepared));
        match query {
            Ok(Ok(ToolExecutionMode::Parallel)) => CallEffect::Parallel,
            Ok(Ok(ToolExecutionMode::Exclusive)) => CallEffect::Exclusive,
            Ok(Err(_)) | Err(_) => CallEffect::Unknown,
        }
    }

    /// 执行一个已准备的调用，返回下一次请求里交给模型的结果。
    ///
    /// 能走到这里，说明准备这个调用时已经拿到过工具运行时服务和权限域。所以下面查不到
    /// 服务的情况，只在准备之后、执行之前权限域被移除，或者服务已经无法查找时才会出现；
    /// 这时这个调用没有办法再取得结果。
    /// 执行已准备的调用，返回结果与钩子改写后实际生效的输入（仅用于展示终态）。
    pub(super) async fn invoke_tool(
        &self,
        prepared: ToolPreparedCall,
    ) -> (ToolResult, Option<serde_json::Value>) {
        let Some(access) = self.tool_runtime() else {
            return (
                failed("tool runtime is unavailable", ToolFailureKind::Unavailable),
                None,
            );
        };
        match access
            .service
            .call_async(move |service, _| async move { service.invoke(prepared).await })
            .await
        {
            Ok(Ok(result)) => {
                let effective = result.effective_arguments().cloned();
                (tool_result(&result), effective)
            }
            Ok(Err(error)) => (runtime_error_result(error), None),
            Err(_) => (
                failed("tool runtime is unavailable", ToolFailureKind::Unavailable),
                None,
            ),
        }
    }

    /// Tool Runtime 与宿主签发的权限域必须同时存在，否则不发起任何调用。
    fn tool_runtime(&self) -> Option<ToolRuntimeAccess> {
        let authority = self.tool_authority.clone()?;
        let plugin_ctx = self.plugin_ctx.as_ref()?;
        match plugin_ctx.get::<ToolRuntimeService>() {
            Ok(service) => Some(ToolRuntimeAccess { service, authority }),
            Err(error) => {
                tracing::debug!(target: super::LOG_TARGET, error = ?error, "tool_runtime_service_lookup_failed");
                None
            }
        }
    }

    fn tool_access(
        &self,
        ctx: &LoopContext,
        authority: &Arc<ToolAuthority>,
    ) -> Option<ToolAccessPolicy> {
        let caller = match authority.caller(
            AgentId::new(ctx.input.agent_context.agent_id.as_str().to_owned()),
            ctx.input.session_id.clone(),
            Vec::new(),
        ) {
            Ok(caller) => caller,
            Err(error) => {
                tracing::warn!(target: super::LOG_TARGET, error = ?error, "tool_caller_identity_invalid");
                return None;
            }
        };
        let policy = ctx
            .input
            .agent_context
            .presenter
            .tool_policy
            .clone()
            .unwrap_or_default();
        let allow = policy.allow.map(|names| {
            names
                .into_iter()
                .filter_map(|name| ToolName::new(name).ok())
                .collect::<BTreeSet<_>>()
        });
        let deny = policy
            .deny
            .into_iter()
            .filter_map(|name| ToolName::new(name).ok())
            .collect::<BTreeSet<_>>();
        ToolAccessPolicy::new(caller, authority.root_scope(), allow, deny).ok()
    }

    /// 调用背景：会话、轮次、代理实例和消息位置。工具运行时用它为运行中的调用
    /// 定位公开事件；`message_id` 为空表示这次调用不在任何消息里。
    pub(super) fn tool_request_context(
        &self,
        ctx: &LoopContext,
        message_id: Option<&str>,
    ) -> CallContext {
        let run_id = ctx.run_id().to_string();
        let mut context = CallContext::new(
            RequestId::new(run_id.clone()),
            TraceId::new(run_id.clone()),
            std::time::Instant::now() + TOOL_DEADLINE,
            SubjectId::from(crate::PLUGIN_ID),
        );
        context.session_id = Some(ctx.input.session_id.clone());
        // 继承树属于这次调用：工具运行时据此把权限询问路由回根节点会话。
        context.inheritance_tree = ctx.inheritance_tree().cloned();
        context.turn_id = ctx
            .open_turn_context()
            .map(|turn| turn.summary.turn_id.clone());
        context.agent_instance_id = Some(ctx.input.agent_instance_id.to_string());
        context.run_id = Some(run_id);
        context.tool_message_id = message_id.map(str::to_owned);
        context.cancellation_token = ctx.control.cancellation.clone();
        // 工具策略关闭后台能力时（后台与 fork 子代理），工具调用不得转后台。
        context.allow_background = super::allow_background(&ctx.input);
        context
    }
}

/// 运行时在准备或执行阶段返回的错误：取消与执行失败分开结算，未启动的调用按拒绝处理。
fn runtime_error_result(error: ToolRuntimeError) -> ToolResult {
    match error {
        ToolRuntimeError::Cancelled => ToolResult::Cancelled,
        ToolRuntimeError::Timeout => failed(&error.to_string(), ToolFailureKind::Timeout),
        ToolRuntimeError::Execution { .. } => {
            failed(&error.to_string(), ToolFailureKind::Execution)
        }
        ToolRuntimeError::Unavailable => failed(&error.to_string(), ToolFailureKind::Unavailable),
        other => rejected(&other.to_string(), None),
    }
}

/// 运行时未能受理或完成调用时的结果；工具体可能已经启动。
fn failed(detail: &str, kind: ToolFailureKind) -> ToolResult {
    ToolResult::Failed {
        kind,
        detail: detail.to_owned(),
    }
}

/// 调用被拒绝、工具体没有启动时的结果。`code` 是拒绝方给出的稳定标识。
fn rejected(reason: &str, code: Option<&str>) -> ToolResult {
    ToolResult::Rejected {
        reason: reason.to_owned(),
        code: code.map(str::to_owned),
    }
}

/// 运行时错误对应的类别；调用方按工具体是否启动决定它算拒绝还是失败。
fn failure_kind(error: &ToolRuntimeError) -> ToolFailureKind {
    match error {
        ToolRuntimeError::Timeout => ToolFailureKind::Timeout,
        ToolRuntimeError::Execution { .. } => ToolFailureKind::Execution,
        ToolRuntimeError::Unavailable => ToolFailureKind::Unavailable,
        _ => ToolFailureKind::Rejected,
    }
}

/// 把工具运行时返回的调用结果转成 Loop 的结果。
///
/// 已完成的调用保留它返回的文字，被拒绝的调用保留拒绝原因。运行时报告的错误按下面的
/// 规则转换，其中取消不看调用是否启动：被取消的调用是被取消的，不是被策略或参数拒绝的。
///
/// | 工具体是否启动 | 运行时给出的结果 | Loop 的结果 |
/// |---|---|---|
/// | 任意 | 取消 | `Cancelled` |
/// | 没有启动 | 其他错误 | `Rejected`，文字是错误说明 |
/// | 已经启动 | 其他错误 | `Failed`，文字是错误说明 |
fn tool_result(result: &ToolInvocationResult) -> ToolResult {
    match result.outcome() {
        Ok(ToolOutcome::Completed(tool)) => ToolResult::Completed(ToolResultData {
            content: tool.content.clone(),
            structured: tool.structured.clone(),
            truncated: tool.truncated,
            is_error: tool.is_error,
        }),
        Ok(ToolOutcome::Denied { reason, code }) => ToolResult::Rejected {
            reason: reason.clone(),
            code: code.clone(),
        },
        Err(error) => match (result.execution(), error) {
            (_, ToolRuntimeError::Cancelled) => ToolResult::Cancelled,
            (ToolExecutionState::NotStarted, error) => rejected(&error.to_string(), None),
            (_, error) => failed(&error.to_string(), failure_kind(error)),
        },
    }
}
