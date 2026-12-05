//! 模型工具调用经 Tool Runtime 发现与执行；运行时未发布时只保留内置的 git-bash。

use super::{LoopContext, LoopEngine, git_bash};
use agent_runtime_contracts::execution_and_scheduling::ToolResult;
use core_contracts::{CallContext, RequestId, SubjectId, ToolCallId, TraceId};
use std::{collections::BTreeSet, time::Duration};
use tool_execution_contracts::{
    ToolAccessPolicy, ToolCall, ToolCallContext, ToolCatalog, ToolExecutionState, ToolGateway,
    ToolInvocationResult, ToolName, ToolOutcome, ToolPreparation, ToolRuntimeError,
    ToolRuntimeService, ToolSchemaQuery, TrustedCaller,
};

/// 单个工具调用的最长等待；Run 的取消令牌仍然是更高优先级的停止信号。
const TOOL_DEADLINE: Duration = Duration::from_secs(600);

impl LoopEngine {
    /// 列出本次 Run 可以提供给模型的工具 schema。
    ///
    /// Tool Runtime 是已注册工具的唯一来源；`git-bash` 不在运行时里，
    /// 只有在工具策略允许时才作为内置工具追加。
    pub(super) async fn tool_schemas(
        &self,
        ctx: &LoopContext,
    ) -> Vec<model_access_contracts::inference::ToolSchema> {
        let policy = ctx.input.agent_context.tool_policy.as_ref();
        let allow = policy
            .and_then(|policy| policy.allow.as_ref())
            .map(|names| {
                names
                    .iter()
                    .filter_map(|name| ToolName::new(name.clone()).ok())
                    .collect::<BTreeSet<_>>()
            });
        let deny = policy
            .map(|policy| {
                policy
                    .deny
                    .iter()
                    .filter_map(|name| ToolName::new(name.clone()).ok())
                    .collect::<BTreeSet<_>>()
            })
            .unwrap_or_default();
        let runtime = match self
            .plugin_ctx
            .as_ref()
            .map(|plugin_ctx| plugin_ctx.get::<ToolRuntimeService>())
        {
            Some(Ok(service)) => Some(service),
            Some(Err(error)) => {
                tracing::debug!(target: super::LOG_TARGET, error = ?error, "tool_runtime_service_lookup_failed");
                None
            }
            None => None,
        };
        let mut schemas = Vec::new();
        if let Some(runtime) = runtime {
            let scope = self.tool_authority.root_scope();
            let caller = self.tool_caller(ctx);
            let query = ToolSchemaQuery::new(
                ToolAccessPolicy::new(caller, scope, allow.clone(), deny.clone())
                    .expect("valid tool access policy"),
            );
            match runtime
                .call_async(move |service, _| async move { service.schemas(&query) })
                .await
            {
                Ok(Ok(snapshot)) => {
                    schemas.extend(snapshot.into_infos().into_iter().map(|info| {
                        model_access_contracts::inference::ToolSchema {
                            name: info.schema.name.to_string(),
                            description: Some(info.schema.description.clone()),
                            input_schema: info.schema.input_schema.clone(),
                            cache_control: None,
                            allowed_callers: None,
                            defer_loading: None,
                            eager_input_streaming: None,
                            strict: None,
                        }
                    }));
                }
                Ok(Err(error)) => {
                    tracing::warn!(target: super::LOG_TARGET, error = ?error, "tool_schema_query_failed");
                }
                Err(error) => {
                    tracing::warn!(target: super::LOG_TARGET, error = ?error, "tool_schema_query_service_failed");
                }
            }
        }
        let bash_name = ToolName::new(git_bash::NAME).expect("valid tool name");
        let allows_bash = !deny.contains(&bash_name)
            && allow
                .as_ref()
                .is_none_or(|allow| allow.contains(&bash_name));
        if allows_bash {
            schemas.retain(|tool| tool.name != git_bash::NAME);
            schemas.push(git_bash::definition());
        }
        // Tool Runtime 已经按 allow/deny 过滤过注册工具；这里只需补齐内置工具的策略判断。
        schemas
    }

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
        let Some(runtime) = self.tool_runtime() else {
            return ToolResult::Rejected("unsupported tool".into());
        };
        let tool_name = match ToolName::new(name) {
            Ok(tool_name) => tool_name,
            Err(_) => return ToolResult::Rejected("invalid tool name".into()),
        };
        if !self.tool_permits(ctx, name) {
            return ToolResult::Rejected("tool is disabled by the tool policy".into());
        }
        let policy = match self.tool_access(ctx) {
            Ok(policy) => policy,
            Err(error) => return ToolResult::Rejected(error.to_string()),
        };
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
        let prepared = match runtime
            .call_async(move |service, _| async move { service.prepare(call, call_context).await })
            .await
        {
            Ok(Ok(preparation)) => preparation,
            Ok(Err(error)) => return ToolResult::Rejected(error.to_string()),
            Err(_) => return ToolResult::Rejected("tool runtime is unavailable".into()),
        };
        let result = match prepared {
            ToolPreparation::Ready(prepared) => {
                match runtime
                    .call_async(move |service, _| async move { service.invoke(prepared).await })
                    .await
                {
                    Ok(Ok(result)) => result,
                    Ok(Err(error)) => return ToolResult::Rejected(error.to_string()),
                    Err(_) => return ToolResult::Rejected("tool runtime is unavailable".into()),
                }
            }
            ToolPreparation::Finished(result) => result,
        };
        tool_result(&result)
    }

    fn tool_runtime(&self) -> Option<cordis_plugin_sdk::ServiceRef<ToolRuntimeService>> {
        self.plugin_ctx
            .as_ref()
            .and_then(|plugin_ctx| plugin_ctx.get::<ToolRuntimeService>().ok())
    }

    /// 实例的工具策略是否仍然提供这个工具名。
    fn tool_permits(&self, ctx: &LoopContext, name: &str) -> bool {
        let Some(policy) = ctx.input.agent_context.tool_policy.as_ref() else {
            return true;
        };
        if policy.deny.iter().any(|denied| denied == name) {
            return false;
        }
        policy
            .allow
            .as_ref()
            .is_none_or(|allow| allow.iter().any(|allowed| allowed == name))
    }

    fn tool_access(&self, ctx: &LoopContext) -> Result<ToolAccessPolicy, ToolRuntimeError> {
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
        ToolAccessPolicy::new(
            self.tool_caller(ctx),
            self.tool_authority.root_scope(),
            allow,
            deny,
        )
        .map_err(ToolRuntimeError::from)
    }

    fn tool_caller(&self, ctx: &LoopContext) -> TrustedCaller {
        let agent = &ctx.input.agent_context.agent_id;
        self.tool_authority
            .caller(
                core_contracts::AgentId::new(agent.as_str().to_owned()),
                ctx.input.session_id.clone(),
                Vec::new(),
            )
            .expect("runtime issued identity")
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
