use crate::v2::loop_runtime::{
    LoopContext, LoopEngine,
    model::types::{LlmOptions, LlmRequest, LlmRequestState},
    phases::model_request::configured_model,
};
use crate::v2::session_context::session_context;
use agent_runtime_contracts::execution_and_scheduling::LoopErrorReason;
use agent_runtime_contracts::execution_and_scheduling::runtime::AgentIdentity;
use agent_runtime_contracts::services::execution_and_scheduling::events as ev;
use context_management_contracts::{
    QuerySource, SessionId,
    context::{
        ContextApi, RequestContext, RequestContextOption, ViewError, service::ContextService,
    },
};
use cordis_plugin_sdk::{Event as _, ServiceLookupError};
use core_contracts::{ModelRef, RequestId};
use model_access_contracts::inference::{AdapterMessage, ContentBlock, MessageContent, Role};

impl LoopEngine {
    /// 上下文组装的业务调用：前后各发布一条通知，结束通知带组装结果或失败原因。
    pub(in crate::v2::loop_runtime) async fn context_assembly(
        &self,
        ctx: &mut LoopContext,
    ) -> Result<(), (LoopErrorReason, String)> {
        let Some(plugin_ctx) = self.plugin_ctx.as_ref() else {
            return self.assemble_context(ctx).await.map(|_| ());
        };
        let started = ev::ContextAssemblyStarted {
            session_id: ctx.input.session_id.clone(),
            run_id: ctx.input.run_id.clone(),
            turn_id: ctx.turn().summary.turn_id.clone(),
        };
        let session_id = started.session_id.clone();
        let run_id = started.run_id.clone();
        let turn_id = started.turn_id.clone();
        let emitted = plugin_ctx.emit::<ev::ContextAssemblyStartedEvent>(
            ev::EventEnvelope::now(ev::ContextAssemblyStartedEvent::NAME, started)
                .with_source(ev::SOURCE)
                .with_session_id(ctx.input.session_id.to_string())
                .with_visibility(ev::ContextAssemblyStartedEvent::VISIBILITY),
        );
        Self::report_emit_failure("loop.context_assembly_started", emitted);
        let result = self.assemble_context(ctx).await;
        let outcome = match &result {
            Ok(message_count) => ev::ContextAssemblyOutcome::Completed {
                message_count: *message_count,
            },
            Err((reason, message)) => ev::ContextAssemblyOutcome::Failed {
                reason: *reason,
                message: message.clone(),
            },
        };
        let emitted = plugin_ctx.emit::<ev::ContextAssemblyCompletedEvent>(
            ev::EventEnvelope::now(
                ev::ContextAssemblyCompletedEvent::NAME,
                ev::ContextAssemblyCompleted {
                    session_id,
                    run_id,
                    turn_id,
                    outcome,
                },
            )
            .with_source(ev::SOURCE)
            .with_session_id(ctx.input.session_id.to_string())
            .with_visibility(ev::ContextAssemblyCompletedEvent::VISIBILITY),
        );
        Self::report_emit_failure("loop.context_assembly_completed", emitted);
        result.map(|_| ())
    }

    /// 组装本轮的模型请求，返回组装出的消息数量；这个方法本身不发布事件。
    async fn assemble_context(
        &self,
        ctx: &mut LoopContext,
    ) -> Result<usize, (LoopErrorReason, String)> {
        let session_id = &ctx.input.session_id;
        let agent = &ctx.input.agent_context;
        let signal = ctx.control.cancellation.clone();
        let query_source = if agent.parent_agent_id.is_some() {
            "subagent"
        } else {
            "main"
        };
        // 未指定模型时传空模型；请求上下文仍按会话装配，模型相关段落由下游按未知模型处理。
        let model = agent
            .presenter
            .model
            .as_ref()
            .map(|model| ModelRef {
                provider_id: Some(model.provider.clone()),
                model_id: model.model.clone(),
            })
            .unwrap_or_else(|| ModelRef {
                provider_id: None,
                model_id: String::new(),
            });
        // 请求上下文由上下文服务提供，它是 Loop 的必需依赖：缺失时直接失败，不退回空上下文。
        let RequestContext {
            mut messages,
            system,
            mut tools,
            ..
        } = tokio::select! {
            biased;
            () = signal.cancelled() => return Err((LoopErrorReason::Cancelled, "cancelled".into())),
            snapshot = self.lookup_request_context(
                session_id,
                agent.identity.clone(),
                model,
                QuerySource(query_source.into()),
            ) => snapshot?,
        };
        // 工具清单由上下文模块经工具目录提供；这里只按实例策略过滤。
        let policy = agent.presenter.tool_policy.as_ref();
        tools.retain(|tool| {
            policy.is_none_or(|policy| {
                !policy.deny.iter().any(|denied| denied == &tool.name)
                    && policy
                        .allow
                        .as_ref()
                        .is_none_or(|allow| allow.iter().any(|allowed| allowed == &tool.name))
            })
        });
        // 会话是对话的唯一来源：用户输入、模型回复、工具结果和追加输入都写入会话，每轮重新
        // 装配即可读到。
        close_incomplete_tools(&mut messages);
        let turn_index = ctx.turns().len() + 1;
        let model = configured_model(&ctx.input);
        let options = LlmOptions {
            max_output_tokens: ctx
                .input
                .agent_context
                .presenter
                .model
                .as_ref()
                .and_then(|model| model.max_tokens),
        };
        let message_count = messages.len();
        agent_telemetry::event!(
            Debug,
            "context_messages_selected",
            message_count = message_count
        );
        ctx.turn_mut().llm.request = LlmRequestState::Prepared(LlmRequest {
            request_id: RequestId::new(format!("{}:{turn_index}", ctx.input.run_id)),
            query_source: query_source.to_owned(),
            model,
            system_prompt: system,
            messages,
            tools,
            options,
        });
        Ok(message_count)
    }

    /// 从宿主获取上下文服务并请求本轮的模型输入。
    async fn lookup_request_context(
        &self,
        session_id: &SessionId,
        agent: AgentIdentity,
        model: ModelRef,
        query_source: QuerySource,
    ) -> Result<RequestContext, (LoopErrorReason, String)> {
        // 上下文服务是 Loop 的必需依赖：没有宿主上下文、服务未发布或未声明都按处理失败返回。
        let Some(plugin_ctx) = &self.plugin_ctx else {
            return Err((
                LoopErrorReason::HandlerFailed,
                CONTEXT_SERVICE_REQUIRED.into(),
            ));
        };
        plugin_ctx
            .get::<ContextService>()
            .map_err(|error| match error {
                ServiceLookupError::Missing { .. } | ServiceLookupError::Undeclared { .. } => (
                    LoopErrorReason::HandlerFailed,
                    CONTEXT_SERVICE_REQUIRED.into(),
                ),
                error => (LoopErrorReason::HandlerFailed, error.to_string()),
            })?
            .call_async(|service, _| async move {
                request_context(service.api.as_ref(), session_id, agent, model, query_source).await
            })
            .await
            .map_err(|error| (LoopErrorReason::HandlerFailed, error.to_string()))?
            .map_err(context_error)
    }
}

/// 按会话、代理和所选模型组装上下文请求。
async fn request_context(
    api: &dyn ContextApi,
    session_id: &SessionId,
    agent: AgentIdentity,
    model: ModelRef,
    query_source: QuerySource,
) -> Result<RequestContext, ViewError> {
    session_context(api, session_id)
        .await?
        .get_request_context(
            session_id,
            None,
            model,
            query_source,
            Some(RequestContextOption {
                agent: Some(agent),
                ..Default::default()
            }),
        )
        .await
}

/// 将上下文视图错误归类为阶段错误。
fn context_error(error: ViewError) -> (LoopErrorReason, String) {
    let message = match error {
        ViewError::SessionAlreadyExists => "session context already exists",
        ViewError::SessionNotFound => "session context not found",
        ViewError::InvalidRevision => "invalid session context revision",
        ViewError::Internal(_) => "session context unavailable",
    };
    (LoopErrorReason::HandlerFailed, message.into())
}

/// 上下文服务缺失时的错误说明；上下文服务是 Loop 的必需依赖。
const CONTEXT_SERVICE_REQUIRED: &str = "context service is required";

/// Preserve unanswered calls and close them with adjacent, explicit unknown outcomes.
fn close_incomplete_tools(messages: &mut Vec<AdapterMessage>) {
    let mut complete = std::collections::HashSet::new();
    let mut valid_results = std::collections::HashSet::new();
    // 同一条回复可能分多次写入工具调用、正文和推理块。在用户继续输入前，
    // 用调用 ID 和位置匹配实际结果，避免后续轮次复用 ID 时覆盖前一轮。
    let mut pending = std::collections::HashMap::new();
    for (message_index, message) in messages.iter().enumerate() {
        let assistant = matches!(message.role, Role::Assistant);
        let MessageContent::Blocks(blocks) = &message.content else {
            if !assistant {
                pending.clear();
            }
            continue;
        };
        for (block_index, block) in blocks.iter().enumerate() {
            let position = (message_index, block_index);
            match block {
                ContentBlock::ToolUse { id, .. } => {
                    pending.insert(id.as_str(), position);
                }
                ContentBlock::ToolResult { tool_use_id, .. } => {
                    if let Some(call) = pending.remove(tool_use_id.as_str()) {
                        complete.insert(call);
                        valid_results.insert(position);
                    }
                }
                _ if !assistant => pending.clear(),
                _ => {}
            }
        }
    }
    let mut synthesized = std::collections::HashSet::new();
    let mut closed = Vec::new();
    for (message_index, mut message) in std::mem::take(messages).into_iter().enumerate() {
        let mut missing = Vec::new();
        if let MessageContent::Blocks(blocks) = &mut message.content {
            let mut block_index = 0;
            blocks.retain(|block| {
                let position = (message_index, block_index);
                block_index += 1;
                match block {
                    ContentBlock::ToolUse { id, .. } => {
                        if !complete.contains(&position) && synthesized.insert(id.clone()) {
                            missing.push(id.clone());
                        }
                        true
                    }
                    ContentBlock::ToolResult { .. } => valid_results.contains(&position),
                    _ => true,
                }
            });
        }
        if matches!(&message.content, MessageContent::Blocks(blocks) if blocks.is_empty()) {
            continue;
        }
        closed.push(message);
        if !missing.is_empty() {
            let mut results = Vec::new();
            for tool_use_id in missing {
                results.push(ContentBlock::ToolResult {
                    tool_use_id,
                    content: Some(MessageContent::Text("tool outcome unknown".into())),
                    is_error: Some(true),
                    cache_control: None,
                });
            }
            closed.push(AdapterMessage {
                role: Role::User,
                content: MessageContent::Blocks(results),
            });
        }
    }
    *messages = closed;
}

#[cfg(test)]
#[path = "../../../../tests/unit/v2/loop_runtime/context_assembly_invoke.rs"]
mod tests;
