//! 模型发起的工具调用经 Tool Runtime 执行；工具清单由上下文模块提供，不在这里查询。

use super::{LoopContext, LoopEngine, git_bash};
use agent_runtime_contracts::execution_and_scheduling::ToolResult;
use core_contracts::{AgentId, CallContext, RequestId, SubjectId, ToolCallId, TraceId};
use std::{collections::BTreeSet, sync::Arc, time::Duration};
use tool_execution_contracts::{
    ToolAccessPolicy, ToolAuthority, ToolCall, ToolCallContext, ToolExecutionState, ToolGateway,
    ToolInvocationResult, ToolName, ToolOutcome, ToolPreparation, ToolRuntimeError,
    ToolRuntimeService,
};

/// 单个工具调用的最长等待；Run 的取消令牌仍然是更高优先级的停止信号。
const TOOL_DEADLINE: Duration = Duration::from_secs(600);

/// 执行工具需要的运行时服务与宿主签发的权限域；任一缺失时内置工具之外全部拒绝。
struct ToolRuntimeAccess {
    service: cordis_plugin_sdk::ServiceRef<ToolRuntimeService>,
    authority: Arc<ToolAuthority>,
}

impl LoopEngine {
    /// 执行一次模型发起的工具调用，返回下一次请求里交给模型的文字。
    pub(super) async fn execute_tool(
        &self,
        ctx: &LoopContext,
        id: &str,
        name: &str,
        input: &serde_json::Value,
    ) -> ToolResult {
        if name == git_bash::NAME {
            if !self.tool_permits(ctx, name) {
                return ToolResult::Rejected("tool is disabled by the tool policy".into());
            }
            return git_bash::execute(input, &ctx.input.cancellation).await;
        }
        let Some(access) = self.tool_runtime() else {
            return ToolResult::Rejected("unsupported tool".into());
        };
        let tool_name = match ToolName::new(name) {
            Ok(tool_name) => tool_name,
            Err(_) => return ToolResult::Rejected("invalid tool name".into()),
        };
        let Some(policy) = self.tool_access(ctx, &access.authority) else {
            return ToolResult::Rejected("tool caller identity is invalid".into());
        };
        if !policy.permits_name(&tool_name) {
            return ToolResult::Rejected("tool is disabled by the tool policy".into());
        }
        let request = self.tool_request_context(ctx);
        let call_context = match ToolCallContext::new(request, policy) {
            Ok(call_context) => call_context,
            Err(error) => return ToolResult::Rejected(error.to_string()),
        };
        let call = ToolCall {
            call_id: ToolCallId::new(id),
            name: tool_name,
            arguments: input.clone(),
        };
        let prepared = match access
            .service
            .call_async(move |service, _| async move { service.prepare(call, call_context).await })
            .await
        {
            Ok(Ok(preparation)) => preparation,
            Ok(Err(error)) => return runtime_error_result(error),
            Err(_) => return ToolResult::Failed("tool runtime is unavailable".into()),
        };
        let result = match prepared {
            ToolPreparation::Ready(prepared) => {
                match access
                    .service
                    .call_async(move |service, _| async move { service.invoke(prepared).await })
                    .await
                {
                    Ok(Ok(result)) => result,
                    Ok(Err(error)) => return runtime_error_result(error),
                    Err(_) => return ToolResult::Failed("tool runtime is unavailable".into()),
                }
            }
            ToolPreparation::Finished(result) => result,
        };
        tool_result(&result)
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

    /// 实例的工具策略是否仍然提供这个工具名。
    fn tool_permits(&self, ctx: &LoopContext, name: &str) -> bool {
        ctx.input
            .agent_context
            .tool_policy
            .as_ref()
            .is_none_or(|policy| {
                !policy.deny.iter().any(|denied| denied == name)
                    && policy
                        .allow
                        .as_ref()
                        .is_none_or(|allow| allow.iter().any(|allowed| allowed == name))
            })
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

    fn tool_request_context(&self, ctx: &LoopContext) -> CallContext {
        let run_id = ctx.run_id().to_string();
        let mut context = CallContext::new(
            RequestId::new(run_id.clone()),
            TraceId::new(run_id),
            std::time::Instant::now() + TOOL_DEADLINE,
            SubjectId::from(crate::PLUGIN_ID),
        );
        context.session_id = Some(ctx.input.session_id.clone());
        context.cancellation_token = ctx.input.cancellation.clone();
        context
    }
}

/// 运行时在准备或执行阶段返回的错误：取消与执行失败分开结算，未启动的调用按拒绝处理。
fn runtime_error_result(error: ToolRuntimeError) -> ToolResult {
    match error {
        ToolRuntimeError::Cancelled => ToolResult::Cancelled,
        ToolRuntimeError::Timeout
        | ToolRuntimeError::Execution { .. }
        | ToolRuntimeError::Unavailable => ToolResult::Failed(error.to_string()),
        other => ToolResult::Rejected(other.to_string()),
    }
}

fn tool_result(result: &ToolInvocationResult) -> ToolResult {
    match result.outcome() {
        Ok(ToolOutcome::Completed(tool)) => ToolResult::Completed(tool.content.clone()),
        Ok(ToolOutcome::Denied { reason, .. }) => ToolResult::Rejected(reason.clone()),
        Err(error) => match (result.execution(), error) {
            (ToolExecutionState::NotStarted, error) => ToolResult::Rejected(error.to_string()),
            (_, ToolRuntimeError::Cancelled) => ToolResult::Cancelled,
            _ => ToolResult::Failed(error.to_string()),
        },
    }
}
