//! 请求上下文组装：会话消息、静态附件段、pre/post hook 的编排与附件消息序列化。

use super::*;
use context_management_contracts::pending_deps::ToolsContext;
use model_access_contracts::inference::{
    AdapterMessage, ContentBlock, MessageContent, Role, SystemBlock, ToolSchema,
};

/// 静态附件服务缺席只记一次：每个模型请求都会走静态附件组装，逐次记录只会刷屏。
static STATIC_ATTACHMENTS_ABSENT_LOGGED: AtomicBool = AtomicBool::new(false);

impl Inner {
    pub(super) async fn request_context(
        &self,
        session_id: &SessionId,
        revision: Option<MessageRevision>,
        model: ModelRef,
        query_source: QuerySource,
    ) -> Result<RequestContext, ViewError> {
        let view = match self.messages(session_id, revision.as_ref()) {
            Ok(view) => view,
            Err(ViewError::SessionNotFound) => {
                self.session
                    .api
                    .open_session(session_id, None, None)
                    .await
                    .map_err(map_session_error)?;
                self.messages(session_id, revision.as_ref())?
            }
            Err(error) => return Err(error),
        };
        let tools = self.tools(session_id, &model);
        let base = self
            .base_request(session_id, &model, &tools, view, query_source.clone())
            .await?;
        let payload = PreContextPayload {
            session_id: session_id.clone(),
            model: model.clone(),
            query_source,
            messages: base.messages.clone(),
            tools: base.tools.clone(),
        };
        self.apply_pre_context(base, payload).await
    }

    /// 组装未被 hook 改写的请求：系统提示词、静态附件段前置、会话消息与工具清单。
    async fn base_request(
        &self,
        session_id: &SessionId,
        model: &ModelRef,
        tools: &ToolsContext,
        view: MessageView,
        query_source: QuerySource,
    ) -> Result<RequestContext, ViewError> {
        let mut system_prompt = self
            .prompt
            .api
            .get_system_prompt(session_id, self.prompt_opts(session_id, model, tools))
            .await
            .map_err(|error| ViewError::Internal(format!("{error:?}")))?;
        // 会话级替换链在基线之后求值：替换整体取代基线，追加段接在末尾。
        self.apply_system_prompt_override(session_id, &mut system_prompt);
        // 请求级附件（静态段 + 组装期收集）是请求级内容：每次组装都重新求值并前置，
        // 不写会话/transcript。会话消息与附件消息在此统一转换为模型适配器格式，
        // 内部各步骤只处理会话消息。
        let mut session_messages = self
            .request_attachment_messages(session_id, model, &view.messages, &query_source)
            .await;
        session_messages.extend(view.messages);
        Ok(RequestContext {
            session_id: session_id.clone(),
            revision: view.revision,
            model: model.clone(),
            query_source,
            system: system_blocks(system_prompt),
            messages: adapter_messages(session_messages),
            tools: tool_schemas(tools),
        })
    }

    /// 发布 pre hook 并应用决策；Abort 清空提示词、消息与工具，Final 应用覆盖项。
    async fn apply_pre_context(
        &self,
        mut request: RequestContext,
        payload: PreContextPayload,
    ) -> Result<RequestContext, ViewError> {
        match self
            .decide::<ContextPreContextEvent>(payload, || PreContextDecision {
                action: DecisionAction::Final,
                system_message_edits: Vec::new(),
                additional_attachments: Vec::new(),
                tools_override: None,
            })
            .await
        {
            Some(PreContextDecision {
                action: DecisionAction::Abort,
                ..
            }) => {
                request.system.clear();
                request.messages.clear();
                request.tools.clear();
                return Ok(request);
            }
            Some(PreContextDecision {
                action: DecisionAction::Final,
                system_message_edits,
                additional_attachments,
                tools_override,
            }) => {
                self.apply_overrides(
                    &mut request,
                    &system_message_edits,
                    tools_override.as_deref(),
                    &additional_attachments,
                );
            }
            // 分发失败：按 fail-open 保持默认组装。
            None => {}
        }
        self.apply_post_context(request).await
    }

    async fn apply_post_context(
        &self,
        mut request: RequestContext,
    ) -> Result<RequestContext, ViewError> {
        let payload = PostContextPayload {
            session_id: request.session_id.clone(),
            messages: request.messages.clone(),
            model: request.model.clone(),
            query_source: request.query_source.clone(),
            context: request.clone(),
        };
        if let Some(PostContextDecision {
            action: DecisionAction::Final,
            system_message_edits,
            additional_attachments,
            tools_override,
        }) = self
            .decide::<ContextPostContextEvent>(payload, || PostContextDecision {
                action: DecisionAction::Final,
                system_message_edits: Vec::new(),
                additional_attachments: Vec::new(),
                tools_override: None,
            })
            .await
        {
            self.apply_overrides(
                &mut request,
                &system_message_edits,
                tools_override.as_deref(),
                &additional_attachments,
            );
        }
        Ok(request)
    }

    /// 把附件转成会话消息：委托 context-attachments 的序列化服务。序列化服务缺席，或服务
    /// 回报该附件无法序列化（类型未登记序列化服务）时直接丢弃该附件，本地不做兜底。
    pub(super) fn attachment_messages(&self, attachments: &[Attachment]) -> Vec<Message> {
        let Ok(service) = self.run.service_snapshot::<ContextAttachmentsService>() else {
            tracing::debug!(target: LOG_TARGET, "attachment_serializer_absent");
            return Vec::new();
        };
        attachments
            .iter()
            .filter_map(
                |attachment| match service.api.attachment_message(attachment) {
                    Ok(message) => Some(message),
                    Err(SessionWriteError::SerializationFailed { attachment_type }) => {
                        tracing::debug!(
                            target: LOG_TARGET,
                            attachment_type = ?attachment_type,
                            "attachment_serialization_declined"
                        );
                        None
                    }
                    Err(error) => {
                        tracing::warn!(
                            target: LOG_TARGET,
                            attachment_type = ?attachment.r#type,
                            error = ?error,
                            "attachment_serialization_failed"
                        );
                        None
                    }
                },
            )
            .collect()
    }

    /// 组装本次请求的请求级附件消息：先求值静态段，再跑组装期收集（`ContextAssembly` 阶段），
    /// 两者都只存在于请求上下文，不进入 session 消息序列。
    async fn request_attachment_messages(
        &self,
        session_id: &SessionId,
        model: &ModelRef,
        messages: &[Message],
        query_source: &QuerySource,
    ) -> Vec<Message> {
        if crate::codeagent::context_attachments::attachments_disabled() {
            return Vec::new();
        }
        let Ok(service) = self.run.service_snapshot::<ContextAttachmentsService>() else {
            if !STATIC_ATTACHMENTS_ABSENT_LOGGED.swap(true, Ordering::Relaxed) {
                tracing::warn!(
                    target: LOG_TARGET,
                    session_id = %session_id,
                    model_id = %model.model_id,
                    error.type = "service_unavailable",
                    "static_attachment_sections_dropped"
                );
            }
            return Vec::new();
        };
        let limits = self.window_limits(session_id, model).await;
        let (context_window, max_input, max_output) =
            (limits.context_window, limits.max_input, limits.max_output);
        // 静态段的旧字段 `collect_type` 仍按本轮请求填写，供尚未迁移的提供方使用；
        // 新代码区分主/子线程请用收集载荷里的 `query_source`。
        #[allow(deprecated)]
        let context = AttachmentContext {
            session_id: session_id.clone(),
            collect_type: CollectType::TurnStart,
            messages: messages.to_vec(),
            context_window,
            model: model.clone(),
        };
        // 组装期收集由 context 主动发起，且先于静态段求值：收集结果与静态段都在会话消息之前进入请求。
        let collected = service
            .api
            .collect_attachments(AttachmentCollectPayload {
                session_id: session_id.clone(),
                query_source: query_source.clone(),
                model: model.clone(),
                messages: context.messages.clone(),
                cancellation: CancellationToken::new(),
                phase: AttachmentCollectPhase::ContextAssembly {
                    context_window,
                    max_input,
                    max_output,
                },
                attachments: Vec::new(),
            })
            .await;
        let mut request_messages = self.attachment_messages(&collected);
        request_messages
            .extend(self.attachment_messages(&service.api.static_attachments(&context)));
        request_messages
    }

    /// 本次请求的窗口上限：由模型服务给出，模型服务不可用时回退计量服务；
    /// 两者都不可用时按 0 上报（不做任何按窗口的截断）。
    async fn window_limits(
        &self,
        session_id: &SessionId,
        model: &ModelRef,
    ) -> context_management_contracts::context::context_token_meter::ContextWindowLimits {
        crate::codeagent::model_service::window_limits(&self.run, session_id, model).await
    }
}

fn system_blocks(prompt: Vec<String>) -> Vec<SystemBlock> {
    prompt
        .into_iter()
        .map(|text| SystemBlock {
            text,
            cache_control: None,
        })
        .collect()
}

fn tool_schemas(tools: &ToolsContext) -> Vec<ToolSchema> {
    tools
        .definitions
        .iter()
        .map(|definition| ToolSchema {
            name: definition.name.clone(),
            description: Some(definition.description.clone()),
            input_schema: definition.parameters.clone(),
            cache_control: None,
            allowed_callers: None,
            defer_loading: None,
            eager_input_streaming: None,
            strict: None,
        })
        .collect()
}

pub(crate) fn adapter_messages(messages: Vec<Message>) -> Vec<AdapterMessage> {
    let mut messages = messages.into_iter().peekable();
    let mut request = Vec::new();
    while let Some(mut message) = messages.next() {
        // Streamed assistant blocks are stored separately under a shared message ID.
        // Replay them as one model message so a batch of tool calls stays together.
        if message.role == MessageRole::Assistant
            && message.kind == MessageKind::Conversation
            && !message.id.0.is_empty()
        {
            while let Some(next) = messages.next_if(|next| {
                next.role == message.role && next.kind == message.kind && next.id == message.id
            }) {
                message.content.extend(next.content);
            }
        }
        request.extend(adapter_message(message));
    }
    request
}

fn adapter_message(message: Message) -> Option<AdapterMessage> {
    // 压缩边界只标记上下文起点，不进入模型消息；摘要消息紧随其后进入请求。
    if message.kind == MessageKind::CompactBoundary {
        return None;
    }
    let role = match message.role {
        MessageRole::Assistant => Role::Assistant,
        MessageRole::System | MessageRole::User | MessageRole::Tool => Role::User,
    };
    // 模型接入层只接受文本、工具调用与结果。附件块把正文作为文本带给模型；
    // 没有文本的附件块，以及图片、文档与扩展块，直接丢弃：否则整次请求会在
    // 发出前被模型接入层的参数校验拒绝。
    let blocks: Vec<ContentBlock> = message
        .content
        .into_iter()
        .filter_map(|block| match block {
            MessageBlock::Text(text) => Some(ContentBlock::Text {
                text,
                citations: None,
                cache_control: None,
            }),
            MessageBlock::Thinking(thinking) => Some(ContentBlock::Thinking {
                thinking,
                signature: None,
            }),
            MessageBlock::ToolUse { id, name, input } => Some(ContentBlock::ToolUse {
                id: id.0,
                name,
                input,
                caller: None,
                cache_control: None,
            }),
            MessageBlock::ToolResult {
                tool_use_id,
                content,
                is_error,
            } => Some(ContentBlock::ToolResult {
                tool_use_id: tool_use_id.0,
                content: Some(MessageContent::Text(match content {
                    serde_json::Value::String(text) => text,
                    other => other.to_string(),
                })),
                is_error: Some(is_error),
                cache_control: None,
            }),
            MessageBlock::Attachment(payload) => {
                attachment_text(&payload).map(|text| ContentBlock::Text {
                    text,
                    citations: None,
                    cache_control: None,
                })
            }
            MessageBlock::Image(_) | MessageBlock::Document(_) | MessageBlock::Extension(_) => None,
        })
        .collect();
    let content = match blocks.as_slice() {
        [] => return None,
        [ContentBlock::Text { text, .. }] => MessageContent::Text(text.clone()),
        _ => MessageContent::Blocks(blocks),
    };
    Some(AdapterMessage { role, content })
}

/// 附件块里可以发给模型的文本：字符串负载的 `content`。非文本负载，或正文为空，返回 `None`。
fn attachment_text(payload: &serde_json::Value) -> Option<String> {
    payload
        .get("content")
        .and_then(serde_json::Value::as_str)
        .filter(|text| !text.is_empty())
        .map(ToString::to_string)
}
