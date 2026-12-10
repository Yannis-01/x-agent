use super::session_append_invoke::session_service;
use super::{LoopContext, LoopEngine};
use crate::v2::envelope::envelope;
use crate::v2::session_context::session_context;
use agent_runtime_contracts::execution_and_scheduling::LoopErrorReason;
use agent_runtime_contracts::services::execution_and_scheduling::events as ev;
use context_management_contracts::{
    SessionId,
    context::{ContextApi, RequestContext, ViewError, service::ContextService},
    pending_deps::QuerySource,
};
use cordis_plugin_sdk::{Event as _, ServiceLookupError};
use core_contracts::ModelRef;
use model_access_contracts::inference::{
    AdapterCall, AdapterMessage, CallPurpose, ContentBlock, MessageContent, Role, SystemBlock,
};

impl LoopEngine {
    /// 上下文组装的业务调用：前后各发布一条通知，结束通知带组装结果或失败原因。
    pub(super) async fn context_assembly(
        &self,
        ctx: &mut LoopContext,
    ) -> Result<(), (LoopErrorReason, String)> {
        let Some(plugin_ctx) = self.plugin_ctx.as_ref() else {
            return self.assemble_context(ctx).await.map(|_| ());
        };
        let started = ev::ContextAssemblyStarted {
            session_id: ctx.input.session_id.clone(),
            run_id: ctx.input.run_id.clone(),
            turn_id: ctx.current_turn.summary.turn_id.clone(),
        };
        let session_id = started.session_id.clone();
        let run_id = started.run_id.clone();
        let turn_id = started.turn_id.clone();
        let emitted = plugin_ctx.emit::<ev::ContextAssemblyStartedEvent>(envelope(
            ev::ContextAssemblyStartedEvent::NAME,
            ctx.input.session_id.to_string(),
            started,
        ));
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
        let emitted = plugin_ctx.emit::<ev::ContextAssemblyCompletedEvent>(envelope(
            ev::ContextAssemblyCompletedEvent::NAME,
            session_id.to_string(),
            ev::ContextAssemblyCompleted {
                session_id,
                run_id,
                turn_id,
                outcome,
            },
        ));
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
        let signal = ctx.input.cancellation.clone();
        let query_source = if agent.parent_agent_id.is_some() {
            "subagent"
        } else {
            "main"
        };
        // 未指定模型时传空模型；请求上下文仍按会话装配，模型相关段落由下游按未知模型处理。
        let model = agent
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
        let snapshot = tokio::select! {
            biased;
            () = signal.cancelled() => return Err((LoopErrorReason::Cancelled, "cancelled".into())),
            result = self.lookup_request_context(
                session_id, model, QuerySource(query_source.into()),
            ) => result?,
        };
        let has_snapshot = snapshot.is_some();
        let (mut messages, system, mut tools) = if let Some(snapshot) = snapshot {
            (snapshot.messages, snapshot.system, snapshot.tools)
        } else {
            let system = (!agent.system_prompt.is_empty())
                .then(|| SystemBlock {
                    text: agent.system_prompt.clone(),
                    cache_control: None,
                })
                .into_iter()
                .collect();
            (Vec::new(), system, Vec::new())
        };
        // 工具清单由上下文模块经工具目录提供；这里只按实例策略过滤。
        let policy = agent.tool_policy.as_ref();
        tools.retain(|tool| {
            policy.is_none_or(|policy| {
                !policy.deny.iter().any(|denied| denied == &tool.name)
                    && policy
                        .allow
                        .as_ref()
                        .is_none_or(|allow| allow.iter().any(|allowed| allowed == &tool.name))
            })
        });
        let sessions = match self.plugin_ctx.as_ref() {
            Some(plugin_ctx) => session_service(plugin_ctx)?,
            None => None,
        };
        // 会话是对话的唯一来源：上下文插件把插队输入、静态段等写成会话消息，每轮重新
        // 装配即可立即生效。没有会话服务时退回「首轮快照 + 本 Run 产生的消息」。
        let messages = if has_snapshot && sessions.is_some() {
            if !ctx.user_input_persisted {
                messages.push(AdapterMessage {
                    role: Role::User,
                    content: MessageContent::Text(ctx.input.prompt.text.clone()),
                });
            }
            close_incomplete_tools(&mut messages);
            messages
        } else {
            ctx.request_messages.get_or_insert_with(|| {
                let prompt = &ctx.input.prompt.text;
                let has_input = ctx.user_input_persisted
                    && messages.last().is_some_and(|message| {
                        message.role == Role::User
                            && match &message.content {
                                MessageContent::Text(text) => text == prompt,
                                MessageContent::Blocks(blocks) => matches!(
                                    blocks.as_slice(),
                                    [ContentBlock::Text { text, .. }] if text == prompt
                                ),
                            }
                    });
                if !has_input {
                    messages.push(AdapterMessage {
                        role: Role::User,
                        content: MessageContent::Text(prompt.clone()),
                    });
                }
                close_incomplete_tools(&mut messages);
                messages
            });
            ctx.request_messages
                .as_ref()
                .expect("request messages were assembled above")
                .iter()
                .chain(&ctx.model_history)
                .cloned()
                .collect()
        };
        let mut metadata = model_access_contracts::inference::CallMetadata::default();
        metadata.query_source = Some(query_source.into());
        ctx.current_turn.request = Some(AdapterCall {
            messages,
            system,
            tools,
            metadata,
            signal,
            purpose: CallPurpose::Primary,
            budget: None,
            task_budget: None,
        });
        let message_count = ctx
            .current_turn
            .request
            .as_ref()
            .map_or(0, |request| request.messages.len());
        Ok(message_count)
    }

    async fn lookup_request_context(
        &self,
        session_id: &SessionId,
        model: ModelRef,
        query_source: QuerySource,
    ) -> Result<Option<RequestContext>, (LoopErrorReason, String)> {
        let Some(plugin_ctx) = &self.plugin_ctx else {
            return Ok(None);
        };
        let service = match plugin_ctx.get::<ContextService>() {
            Ok(service) => service,
            Err(ServiceLookupError::Missing { .. } | ServiceLookupError::Undeclared { .. }) => {
                return Ok(None);
            }
            Err(error) => return Err((LoopErrorReason::HandlerFailed, error.to_string())),
        };
        service
            .call_async(|service, _| async move {
                request_context(service.api.as_ref(), session_id, model, query_source).await
            })
            .await
            .map_err(|error| (LoopErrorReason::HandlerFailed, error.to_string()))?
            .map(Some)
            .map_err(context_error)
    }
}

async fn request_context(
    api: &dyn ContextApi,
    session_id: &SessionId,
    model: ModelRef,
    query_source: QuerySource,
) -> Result<RequestContext, ViewError> {
    session_context(api, session_id)
        .await?
        .get_request_context(session_id, None, model, query_source)
        .await
}

fn context_error(error: ViewError) -> (LoopErrorReason, String) {
    let message = match error {
        ViewError::SessionAlreadyExists => "session context already exists",
        ViewError::SessionNotFound => "session context not found",
        ViewError::InvalidRevision => "invalid session context revision",
        ViewError::Internal(_) => "session context unavailable",
    };
    (LoopErrorReason::HandlerFailed, message.into())
}

/// Preserve unanswered calls and close them with adjacent, explicit unknown outcomes.
fn close_incomplete_tools(messages: &mut Vec<AdapterMessage>) {
    let mut complete = std::collections::HashSet::new();
    let mut valid_results = std::collections::HashSet::new();
    let mut pending = Vec::new();
    for (message_index, message) in messages.iter().enumerate() {
        match &message.content {
            MessageContent::Blocks(blocks) => {
                for (block_index, block) in blocks.iter().enumerate() {
                    match block {
                        ContentBlock::ToolUse { id, .. } => pending.push(id),
                        ContentBlock::ToolResult { tool_use_id, .. }
                            if pending.contains(&tool_use_id) =>
                        {
                            complete.insert(tool_use_id.clone());
                            valid_results.insert((message_index, block_index));
                        }
                        _ => pending.clear(),
                    }
                }
            }
            MessageContent::Text(_) => pending.clear(),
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
                        if !complete.contains(id) && synthesized.insert(id.clone()) {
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
#[path = "../../../tests/unit/v2/loop_runtime/context_assembly_invoke.rs"]
mod tests;
