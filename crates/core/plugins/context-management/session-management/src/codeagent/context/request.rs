//! 请求上下文组装：会话消息、请求级附件、pre/post hook 的编排，以及会话消息到模型消息的转换。

use super::*;
use context_management_contracts::session::MessageExt;
use model_access_contracts::inference::{
    AdapterMessage, ContentBlock, MessageContent, Role, SystemBlock, ToolSchema,
};

/// 静态附件服务缺席只记一次：每个模型请求都会走静态附件组装，逐次记录只会刷屏。
static STATIC_ATTACHMENTS_ABSENT_LOGGED: AtomicBool = AtomicBool::new(false);

/// 附件和扩展消息到模型消息的转换。
pub(crate) trait AttachmentRenderer {
    /// 这条附件给模型的消息；`Err` 表示不发给模型。
    fn serialize_attachment(
        &self,
        attachment: &AttachmentMessage,
    ) -> Result<AdapterMessage, SessionError>;
}

/// 委托 context-attachments：先查它按会话缓存的转换结果，没有缓存时调用提供方登记的序列化服务。
struct ServiceRenderer<'a> {
    service: Arc<ContextAttachmentsService>,
    session_id: &'a SessionId,
}

impl AttachmentRenderer for ServiceRenderer<'_> {
    fn serialize_attachment(
        &self,
        attachment: &AttachmentMessage,
    ) -> Result<AdapterMessage, SessionError> {
        self.service
            .api
            .serialize_attachment(self.session_id, attachment)
    }
}

/// context-attachments 缺席时的回退：没有序列化服务的登记表，附件和扩展消息都不发给模型。
struct AbsentRenderer;

impl AttachmentRenderer for AbsentRenderer {
    fn serialize_attachment(
        &self,
        attachment: &AttachmentMessage,
    ) -> Result<AdapterMessage, SessionError> {
        let _ = attachment;
        Err(SessionError::Internal(
            "context-attachments service is unavailable".to_owned(),
        ))
    }
}

impl Inner {
    pub(super) async fn request_context(
        &self,
        session_id: &SessionId,
        revision: Option<MessageRevision>,
        model: ModelRef,
        query_source: QuerySource,
    ) -> Result<RequestContext, ViewError> {
        // 读取指定修订是精确快照，不触发收集。读取最新修订时，先把组装期收集到的附件写入
        // 会话，再取写入后的消息视图。
        let view = if revision.is_some() {
            self.session_view(session_id, revision.as_ref()).await?
        } else {
            let view = self.session_view(session_id, None).await?;
            self.append_assembled_attachments(session_id, &model, &query_source, &view)
                .await;
            self.session_view(session_id, None).await?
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

    /// 会话的消息视图；会话未登记（例如进程重启后尚未加载）时先从转录恢复。
    async fn session_view(
        &self,
        session_id: &SessionId,
        revision: Option<&MessageRevision>,
    ) -> Result<MessageView, ViewError> {
        match self.messages(session_id, revision) {
            Ok(view) => Ok(view),
            Err(ViewError::SessionNotFound) => {
                self.session
                    .api
                    .open_session(session_id, None, None)
                    .await
                    .map_err(map_session_error)?;
                self.messages(session_id, revision)
            }
            Err(error) => Err(error),
        }
    }

    /// 组装期收集：把这次收集到的附件写入会话。它们和生命周期时机收集到的附件一样进入会话
    /// 消息列表；同一附件是否只写一次由提供方自己控制。写入失败只记日志，本次请求照常组装。
    async fn append_assembled_attachments(
        &self,
        session_id: &SessionId,
        model: &ModelRef,
        query_source: &QuerySource,
        view: &MessageView,
    ) {
        if crate::codeagent::context_attachments::attachments_disabled() {
            return;
        }
        let Ok(service) = self.run.service_snapshot::<ContextAttachmentsService>() else {
            return;
        };
        let limits = self.window_limits(session_id, model).await;
        let collected = service
            .api
            .collect_attachments(AttachmentCollectPayload {
                session_id: session_id.clone(),
                query_source: query_source.clone(),
                model: model.clone(),
                messages: view.messages.clone(),
                cancellation: CancellationToken::new(),
                phase: AttachmentCollectPhase::ContextAssembly {
                    context_window: limits.context_window,
                    max_input: limits.max_input,
                    max_output: limits.max_output,
                },
                attachments: Vec::new(),
            })
            .await;
        let collected = collected.unwrap_or_else(|error| {
            tracing::warn!(
                target: LOG_TARGET,
                session_id = %session_id,
                error = ?error,
                "assembled_attachment_collect_failed"
            );
            Vec::new()
        });
        for attachment in collected {
            if let Err(error) = self
                .session
                .api
                .append_message(session_id, Message::Attachment(attachment), None)
                .await
            {
                tracing::warn!(
                    target: LOG_TARGET,
                    session_id = %session_id,
                    error = ?error,
                    "assembled_attachment_write_failed"
                );
            }
        }
    }

    /// 组装未被 hook 改写的请求：系统提示词、前置的静态附件、会话消息与工具清单。
    async fn base_request(
        &self,
        session_id: &SessionId,
        model: &ModelRef,
        tools: &[ToolSchema],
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
            .static_attachment_messages(session_id, model, &view.messages)
            .await;
        session_messages.extend(view.messages);
        let messages = self.adapter_messages(session_id, &query_source, session_messages);
        Ok(RequestContext {
            session_id: session_id.clone(),
            revision: view.revision,
            model: model.clone(),
            query_source,
            system: system_blocks(system_prompt),
            messages,
            tools: tools.to_vec(),
        })
    }

    /// 会话消息与附件消息 → 模型消息；附件经 context-attachments 转换，缓存按会话区分。
    ///
    /// 转换完成后把 `(Message, AdapterMessage)` 交给登记的消息适配器改写模型侧内容；
    /// 没有登记时结果与未引入 hook 前逐字一致。
    pub(super) fn adapter_messages(
        &self,
        session_id: &SessionId,
        query_source: &QuerySource,
        messages: Vec<Message>,
    ) -> Vec<AdapterMessage> {
        let renderer = attachment_renderer(&self.run, session_id);
        let mut pairs = adapter_message_pairs(messages, &*renderer);
        for (message, adapter) in &mut pairs {
            self.message_adapters
                .apply(session_id, query_source, message, adapter);
        }
        pairs.into_iter().map(|(_, adapter)| adapter).collect()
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

    /// 请求级附件消息（静态段与 hook 追加的附件）：原样进入本次请求，不写入会话。
    /// 它们没有 `uuid`，发给模型的消息不进缓存。
    pub(super) fn attachment_messages(&self, attachments: &[AttachmentMessage]) -> Vec<Message> {
        attachments
            .iter()
            .cloned()
            .map(Message::Attachment)
            .collect()
    }

    /// 组装本次请求的静态附件消息：求值静态段并转成附件消息。静态段只存在于请求上下文，排在
    /// 会话消息之前，不进入会话消息列表。
    async fn static_attachment_messages(
        &self,
        session_id: &SessionId,
        model: &ModelRef,
        messages: &[Message],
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
        // 静态段的旧字段 `collect_type` 仍按本轮请求填写，供尚未迁移的提供方使用；
        // 新代码区分主/子线程请用收集载荷里的 `query_source`。
        #[allow(deprecated)]
        let context = AttachmentContext {
            session_id: session_id.clone(),
            collect_type: CollectType::TurnStart,
            messages: messages.to_vec(),
            context_window: limits.context_window,
            model: model.clone(),
        };
        let attachments = service
            .api
            .static_attachments(&context)
            .unwrap_or_else(|error| {
                tracing::warn!(
                    target: LOG_TARGET,
                    session_id = %session_id,
                    error = ?error,
                    "static_attachment_sections_failed"
                );
                Vec::new()
            });
        self.attachment_messages(&attachments)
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

/// 附件到模型消息的转换：context-attachments 在场时委托它，缺席时附件和扩展消息都不发给模型。
pub(crate) fn attachment_renderer<'a>(
    run: &'a PluginRunContext,
    session_id: &'a SessionId,
) -> Box<dyn AttachmentRenderer + 'a> {
    match run.service_snapshot::<ContextAttachmentsService>() {
        Ok(service) => Box::new(ServiceRenderer {
            service,
            session_id,
        }),
        Err(_) => Box::new(AbsentRenderer),
    }
}

/// 会话消息与附件消息 → 模型消息。
///
/// 流式回复的各个内容块按同一个消息标识分开存储；这里把它们合并成一条模型消息，使一批工具调用
/// 留在同一条消息里。附件和扩展消息经 `attachments` 转换，转换失败的附件不进入请求。
/// 返回的配对用于在转换后求值消息适配器（见 [`super::message_adapter`]）。
pub(crate) fn adapter_message_pairs(
    messages: Vec<Message>,
    attachments: &dyn AttachmentRenderer,
) -> Vec<(Message, AdapterMessage)> {
    let mut messages = messages.into_iter().peekable();
    let mut request = Vec::with_capacity(messages.size_hint().0);
    while let Some(mut message) = messages.next() {
        let Message::Assistant(body) = &mut message else {
            if let Some(adapter) = adapter_message(&message, attachments) {
                request.push((message, adapter));
            }
            continue;
        };
        let id = body.head.id.clone();
        if !id.0.is_empty() {
            while let Some(next) = messages
                .next_if(|next| matches!(next, Message::Assistant(next) if next.head.id == id))
            {
                if let Message::Assistant(next) = next {
                    body.content.extend(next.content);
                }
            }
        }
        if let Some(adapter) = adapter_message(&message, attachments) {
            request.push((message, adapter));
        }
    }
    request
}

/// 会话消息与附件消息 → 模型消息（丢弃配对的来源消息）。
pub(crate) fn adapter_messages(
    messages: Vec<Message>,
    attachments: &dyn AttachmentRenderer,
) -> Vec<AdapterMessage> {
    adapter_message_pairs(messages, attachments)
        .into_iter()
        .map(|(_, adapter)| adapter)
        .collect()
}

fn adapter_message(
    message: &Message,
    attachments: &dyn AttachmentRenderer,
) -> Option<AdapterMessage> {
    let role = match message {
        // 两个边界只标记历史中的位置，不进入模型消息。
        Message::CompactBoundary(_) | Message::RevertBoundary(_) => return None,
        Message::Attachment(body) | Message::Extension(body) => {
            return match attachments.serialize_attachment(body) {
                Ok(message) => Some(message),
                Err(error) => {
                    tracing::debug!(
                        target: LOG_TARGET,
                        error = ?error,
                        "attachment_not_sent_to_model"
                    );
                    None
                }
            };
        }
        Message::System(_) | Message::User(_) | Message::Tool(_) => Role::User,
        Message::Assistant(_) => Role::Assistant,
    };
    // 模型接入层只接受文本、思考、工具调用与结果；图片和文档块直接丢弃：否则整次请求会在
    // 发出前被模型接入层的参数校验拒绝。
    let blocks: Vec<ContentBlock> = message
        .blocks()
        .iter()
        .filter_map(|block| match block {
            MessageBlock::Text { text } => Some(ContentBlock::Text {
                text: text.clone(),
                citations: None,
                cache_control: None,
            }),
            MessageBlock::Thinking { thinking } => Some(ContentBlock::Thinking {
                thinking: thinking.clone(),
                signature: None,
            }),
            MessageBlock::ToolUse { id, name, input } => Some(ContentBlock::ToolUse {
                id: id.as_str().to_owned(),
                name: name.clone(),
                input: input.clone(),
                caller: None,
                cache_control: None,
            }),
            MessageBlock::ToolResult {
                tool_use_id,
                content,
                is_error,
            } => Some(ContentBlock::ToolResult {
                tool_use_id: tool_use_id.as_str().to_owned(),
                content: Some(MessageContent::Text(match content {
                    serde_json::Value::String(text) => text.clone(),
                    other => other.to_string(),
                })),
                is_error: Some(*is_error),
                cache_control: None,
            }),
            MessageBlock::Image { value: _ } | MessageBlock::Document { value: _ } => None,
        })
        .collect();
    let content = match blocks.as_slice() {
        [] => return None,
        [ContentBlock::Text { text, .. }] => MessageContent::Text(text.clone()),
        _ => MessageContent::Blocks(blocks),
    };
    Some(AdapterMessage { role, content })
}
