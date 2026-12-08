//! `context` 插件经真实 Cordis 运行时挂载后的行为：会话上下文句柄生命周期与请求上下文组装。
//!
//! `SessionService` 由共享的 `FakeSessionPlugin` 提供；`ContextPromptService` 由本文件内的
//! `FakePromptPlugin` 提供，不依赖并行开发中的 context-prompt 插件。

use codeagent_plugin_session_management::ContextServiceSnapshot;
mod support;

use support::env_lock::env_lock;
use support::prompt::{FakePrompt, FakePromptPlugin};

use std::convert::Infallible;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use codeagent_plugin_session_management::plugin::codeagent::context::ContextPlugin;
use context_management_contracts::BoxFuture;
use context_management_contracts::DecisionAction;
use context_management_contracts::context::context_attachments::{
    AttachmentCollectPayload, AttachmentCollectPhase, AttachmentSectionHandle,
    AttachmentSerializeService, StaticAttachmentProvider,
};
use context_management_contracts::context::context_token_meter::{
    AgentTokenDetail, AttachmentEstimator, CategoryOpts, ContextTokenMeterApi, ContextWindowLimits,
    CountTokensError, McpToolTokenDetail, MemoryFileTokenDetail, MeterError, SkillTokenDetail,
    TokenCategory, TokenDetails, TokenEstimate,
};
use context_management_contracts::context::service::{
    ContextAttachmentsService, ContextPostContextEvent, ContextPreContextEvent, ContextService,
    ContextTokenMeterService,
};
use context_management_contracts::context::{
    Attachment, AttachmentContext, AttachmentType, ContextAttachmentsApi, ContextCommandArgs,
    NormalizedTokenUsage, PostContextDecision, PostContextPayload, PreContextDecision,
    PreContextPayload, RequestContext, SessionWriteError, SystemMessageEdit, ViewError,
    parse_context_command,
};
use context_management_contracts::pending_deps::QuerySource;
use context_management_contracts::pending_deps::ToolCatalogService;
use context_management_contracts::pending_deps::{ToolCatalogApi, ToolCatalogError};
use context_management_contracts::pending_deps::{ToolDefinition, ToolUseId, ToolsContext};
use context_management_contracts::session::service::{
    SessionClosedEvent, SessionCreatedEvent, SessionService, SessionStateRestoredEvent,
};
use context_management_contracts::session::{
    AppendMessageError, CloseReport, CreateSessionParams, CrossProjectResumeResult,
    DeleteMessageError, ExportResponse, InsertMessageError, ListSessionsParams, Message,
    MessageBlock, MessageId, MessageKind, MessageRange, MessageRevision, MessageRole, MessageView,
    MessageWriteError, ReplaceMessageError, ResetMessagesError, RewindMessageError, SessionApi,
    SessionClosedPayload, SessionCreatedPayload, SessionError, SessionHandle, SessionInfo,
    SessionLogEntry, SessionResponse, SessionRestoreSource, SessionStateRestoredPayload,
};
use context_management_contracts::transcript::AppendReceipt;
use cordis_plugin_sdk::{
    CallbackError, Context, Event, FiberHandle, InjectSpec, Listener, ListenerOptions, Plugin,
    PluginRunContext, ResourceError, Runtime, Service, sdk::FunctionPlugin,
};
use core_contracts::CancellationToken;
use core_contracts::ModelRef;
use core_contracts::SessionId;
use model_access_contracts::inference::{
    AdapterMessage, ContentBlock, MessageContent, Role, SystemBlock, ToolSchema,
};

/// 依次挂载 `FakeSessionPlugin` → `FakePromptPlugin`（"SYS"）→ `ContextPlugin`。
async fn mounted(fake: Arc<support::FakeSession>) -> (Runtime, Context, Arc<ContextService>) {
    mounted_with(fake, FakePrompt::new("SYS")).await
}

/// 同 [`mounted`]，但由用例指定假提示词服务（例如需要读取 cwd 或失效留痕时）。
async fn mounted_with(
    fake: Arc<support::FakeSession>,
    prompt: FakePrompt,
) -> (Runtime, Context, Arc<ContextService>) {
    let (runtime, root) = support::runtime();
    root.plugin(support::FakeSessionPlugin, fake).await.unwrap();
    root.plugin(FakePromptPlugin, prompt).await.unwrap();
    root.plugin(ContextPlugin, ()).await.unwrap();
    let context = root.service_snapshot::<ContextService>().unwrap();
    (runtime, root, context)
}

/// 先挂可选服务，再启动 `ContextPlugin`；Cordis 0.3 只向插件暴露 `InjectSpec` 声明的依赖。
async fn mounted_with_setup<F, Fut, T>(
    fake: Arc<support::FakeSession>,
    prompt: FakePrompt,
    setup: F,
) -> (Runtime, Context, Arc<ContextService>)
where
    F: FnOnce(Context) -> Fut,
    Fut: std::future::Future<Output = T>,
{
    let (runtime, root) = support::runtime();
    root.plugin(support::FakeSessionPlugin, fake).await.unwrap();
    root.plugin(FakePromptPlugin, prompt).await.unwrap();
    setup(root.clone()).await;
    root.plugin(ContextPlugin, ()).await.unwrap();
    let context = root.service_snapshot::<ContextService>().unwrap();
    (runtime, root, context)
}

/// 经独立插件把 `listener` 注册为全局 hook 订阅方；返回的句柄须存活到断言结束。
async fn subscribe<E>(root: &Context, listener: Listener<E>) -> FiberHandle
where
    E: Event,
{
    let listener = Mutex::new(Some(listener));
    root.plugin(
        FunctionPlugin::new(
            "test.context-hook",
            move |run: PluginRunContext, _: Arc<()>| {
                let registered = listener
                    .lock()
                    .unwrap()
                    .take()
                    .ok_or_else(|| std::io::Error::other("subscriber applied twice"))
                    .and_then(|listener| {
                        run.on(listener.options(ListenerOptions::global()))
                            .map(|_| ())
                            .map_err(std::io::Error::other)
                    });
                async move { registered }
            },
        ),
        (),
    )
    .await
    .unwrap()
}

fn msg(id: &str, role: MessageRole) -> Message {
    Message {
        id: MessageId(id.into()),
        uuid: id.into(),
        role,
        kind: MessageKind::Conversation,
        content: vec![MessageBlock::Text("t".into())],
        timestamp: String::new(),
        model_response_id: None,
        usage: None,
        synthesized: false,
        is_api_error: false,
        stop_reason: None,
        is_persist: true,
        is_mute: false,
        meta: Default::default(),
    }
}

fn attachment(text: &str) -> Attachment {
    Attachment {
        r#type: AttachmentType::ChangedFiles,
        content: Arc::new(text.to_string()),
    }
}

/// 只含一个指定块的会话消息。
fn block_message(id: &str, role: MessageRole, block: MessageBlock) -> Message {
    let mut message = msg(id, role);
    message.content = vec![block];
    message
}

/// 会话里的附件消息：用户侧的附件类别消息，只含一个附件块（与附件服务写会话时的形态一致）。
fn attachment_block_message(id: &str, block: serde_json::Value) -> Message {
    let mut message = block_message(id, MessageRole::User, MessageBlock::Attachment(block));
    message.kind = MessageKind::Attachment;
    message
}

/// 指定文本的消息：用于计量与分项分解的确定性断言。
fn msg_with_text(id: &str, role: MessageRole, text: &str) -> Message {
    let mut message = msg(id, role);
    message.content = vec![MessageBlock::Text(text.to_string())];
    message
}

fn tool() -> ToolDefinition {
    ToolDefinition::new("t", "", serde_json::json!({}))
}

/// 与 `tool()` 对应的模型侧工具定义：hook 的 `tools_override` 使用这一格式。
fn tool_schema() -> ToolSchema {
    ToolSchema {
        name: "t".into(),
        description: Some(String::new()),
        input_schema: serde_json::json!({}),
        cache_control: None,
        allowed_callers: None,
        defer_loading: None,
        eager_input_streaming: None,
        strict: None,
    }
}

/// 提示词文本：`RequestContext.system` 由系统块组成，这里取出各块的文本。
fn system_texts(request: &RequestContext) -> Vec<&str> {
    request
        .system
        .iter()
        .map(|block| block.text.as_str())
        .collect()
}

/// 单行系统提示词块。
fn system_block(text: &str) -> SystemBlock {
    SystemBlock {
        text: text.to_owned(),
        cache_control: None,
    }
}

/// `RequestContext.messages` 中的附件消息：用户角色，附件正文作为文本带给模型。
fn assert_adapter_attachment_message(message: &AdapterMessage, text: &str) {
    assert_adapter_text_message(message, MessageRole::User, text);
}

/// 会话消息在 `RequestContext.messages` 中的形态：角色保留，文本块原样带出。
/// `msg()` 生成的消息都是单个文本块。
fn assert_adapter_text_message(message: &AdapterMessage, role: MessageRole, text: &str) {
    let expected = match role {
        MessageRole::Assistant => Role::Assistant,
        MessageRole::System | MessageRole::User | MessageRole::Tool => Role::User,
    };
    assert_eq!(message.role, expected);
    assert_eq!(message.content, MessageContent::Text(text.to_owned()));
}

/// 测试固定的请求模型：非空值才能证明模型真的从调用方流到组装结果。
fn model() -> ModelRef {
    support::model_ref("test-model")
}

/// 测试固定的请求来源：主线程。
fn query_source() -> QuerySource {
    QuerySource("repl_main_thread".into())
}

/// 默认流程的组装结果：提示词来自 FakePrompt，消息与修订取自会话快照，
/// 工具清单在未挂载工具目录时为空。
fn assert_default_assembly(
    request: &RequestContext,
    fake: &support::FakeSession,
    session_id: &SessionId,
) {
    assert_eq!(request.session_id, *session_id);
    assert_eq!(system_texts(request), ["SYS"]);
    // 请求消息是模型适配器格式：条数、顺序与会话快照一致，角色与文本原样带出。
    let snapshot = fake.messages_snapshot();
    assert_eq!(request.messages.len(), snapshot.len());
    for (message, original) in request.messages.iter().zip(&snapshot) {
        assert_adapter_text_message(message, original.role, "t");
    }
    assert_eq!(request.revision.revision_id, fake.revision().to_string());
    assert_eq!(request.model, model());
    assert!(request.tools.is_empty());
}

/// 由附件生成的消息：用户侧附件消息，单个 `changed_files` 附件块。
#[allow(dead_code)]
fn assert_attachment_message(message: &Message, text: &str) {
    assert_eq!(message.role, MessageRole::User);
    assert_eq!(message.kind, MessageKind::Attachment);
    let [MessageBlock::Attachment(value)] = &message.content[..] else {
        panic!("expected one attachment block, got {:?}", message.content);
    };
    assert_eq!(value["type"], "changed_files");
    assert_eq!(value["content"], text);
}

/// 假工具目录：固定返回构造时给定的工具清单。
struct FakeCatalog {
    tools: ToolsContext,
}

impl ToolCatalogApi for FakeCatalog {
    fn list_tools(&self, _session_id: &SessionId) -> Result<ToolsContext, ToolCatalogError> {
        Ok(self.tools.clone())
    }
}

/// 把工具清单发布为当前代次的 `ToolCatalogService`。
struct FakeCatalogPlugin;

impl Plugin for FakeCatalogPlugin {
    type Config = ToolsContext;
    type Input = ToolsContext;
    type PrepareError = Infallible;
    type ApplyError = ResourceError;

    fn name(&self) -> &str {
        ToolCatalogService::NAME
    }

    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(config)
    }

    fn inject(&self, _input: &Self::Input) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(
        &self,
        context: PluginRunContext,
        tools: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        context.provide(Arc::new(ToolCatalogService {
            api: Box::new(FakeCatalog {
                tools: tools.clone(),
            }),
        }))?;
        Ok(())
    }
}

/// 按固定口径计量、窗口固定的假 token 服务：只有消息时每条消息 `message_tokens`，
/// 只有工具时每条工具 `tool_tokens`，countTokens 每条合成消息 `api_tokens`。
/// `fails` 为真时所有计量入口都返回 `Err`，模拟在仓的 meter 桩；
/// `memory_tokens` / `skill_tokens` / `details` 是 `/context` 分类与明细提供方的返回值。
#[derive(Clone)]
struct FakeMeter {
    message_tokens: u64,
    tool_tokens: u64,
    api_tokens: u64,
    window: u64,
    fails: bool,
    memory_tokens: u64,
    skill_tokens: u64,
    details: TokenDetails,
    last_usage: Option<NormalizedTokenUsage>,
}

impl FakeMeter {
    /// 可用的假计量：按条计费，窗口固定；分类与明细默认都是零值/空表。
    fn working(message_tokens: u64, tool_tokens: u64, api_tokens: u64, window: u64) -> Self {
        Self {
            message_tokens,
            tool_tokens,
            api_tokens,
            window,
            fails: false,
            memory_tokens: 0,
            skill_tokens: 0,
            details: TokenDetails::default(),
            last_usage: None,
        }
    }

    /// 分类计量：memory / skills 两个分类的返回值。
    fn with_categories(mut self, memory_tokens: u64, skill_tokens: u64) -> Self {
        self.memory_tokens = memory_tokens;
        self.skill_tokens = skill_tokens;
        self
    }

    /// 明细列表：记忆文件 / MCP 工具 / 自定义 agent / skill。
    fn with_details(mut self, details: TokenDetails) -> Self {
        self.details = details;
        self
    }

    /// 最近一次 API 用量：由用例指定，验证 `get_usage` / `api_usage` 确实转发到 meter。
    fn with_last_usage(mut self, usage: NormalizedTokenUsage) -> Self {
        self.last_usage = Some(usage);
        self
    }

    /// 所有入口失败的假计量：用于验证本地粗估兜底。
    fn failing(window: u64) -> Self {
        Self {
            message_tokens: 0,
            tool_tokens: 0,
            api_tokens: 0,
            window,
            fails: true,
            memory_tokens: 0,
            skill_tokens: 0,
            details: TokenDetails::default(),
            last_usage: None,
        }
    }
}

impl ContextTokenMeterApi for FakeMeter {
    fn get_token(
        &self,
        _session_id: &SessionId,
        messages: &[Message],
        tools: &ToolsContext,
        _model: &ModelRef,
        _input_only: bool,
    ) -> Result<u64, MeterError> {
        if self.fails {
            return Err(MeterError::EstimateFailed("meter unavailable".into()));
        }
        if messages.is_empty() {
            return Ok(tools.definitions.len() as u64 * self.tool_tokens);
        }
        Ok(messages.len() as u64 * self.message_tokens)
    }

    fn estimate_text(&self, text: &str, _model: &ModelRef) -> Result<u64, MeterError> {
        if self.fails {
            return Err(MeterError::EstimateFailed("meter unavailable".into()));
        }
        Ok((text.chars().count() / 4) as u64)
    }

    fn estimate_messages(
        &self,
        messages: &[Message],
        _model: &ModelRef,
    ) -> Result<u64, MeterError> {
        if self.fails {
            return Err(MeterError::EstimateFailed("meter unavailable".into()));
        }
        Ok(messages.len() as u64 * self.message_tokens)
    }

    fn estimate_tools(&self, tools: &ToolsContext, _model: &ModelRef) -> Result<u64, MeterError> {
        if self.fails {
            return Err(MeterError::EstimateFailed("meter unavailable".into()));
        }
        Ok(tools.definitions.len() as u64 * self.tool_tokens)
    }

    fn estimate_attachment(
        &self,
        _attachment: &Attachment,
        _model: &ModelRef,
    ) -> Result<TokenEstimate, MeterError> {
        if self.fails {
            return Err(MeterError::EstimateFailed("meter unavailable".into()));
        }
        Ok(TokenEstimate {
            tokens: self.message_tokens,
            estimator_id: "fake".into(),
        })
    }

    fn get_last_api_usage(
        &self,
        _session_id: &SessionId,
        _messages: &[Message],
    ) -> Result<Option<NormalizedTokenUsage>, MeterError> {
        if self.fails {
            return Err(MeterError::EstimateFailed("meter unavailable".into()));
        }
        Ok(self.last_usage)
    }

    fn get_effective_context_window_size(
        &self,
        _session_id: &SessionId,
        _model: &ModelRef,
    ) -> Result<ContextWindowLimits, MeterError> {
        if self.fails {
            return Err(MeterError::EstimateFailed("meter unavailable".into()));
        }
        Ok(ContextWindowLimits {
            context_window: self.window,
            max_input: self.window,
            max_output: 0,
        })
    }

    fn register_attachment_estimate(
        &self,
        _attachment_type: &str,
        _estimator: Box<dyn AttachmentEstimator>,
    ) -> Result<(), MeterError> {
        Ok(())
    }

    /// 分类计量：只有 memory / skills 两个分类有提供方，其余分类按无提供方报错。
    fn get_token_category(
        &self,
        _session_id: &SessionId,
        category: TokenCategory,
        _opts: &CategoryOpts,
    ) -> Result<u64, MeterError> {
        if self.fails {
            return Err(MeterError::EstimateFailed("meter unavailable".into()));
        }
        match category {
            TokenCategory::Memory => Ok(self.memory_tokens),
            TokenCategory::Skill => Ok(self.skill_tokens),
            other => Err(MeterError::EstimateFailed(format!(
                "no provider for {other:?}"
            ))),
        }
    }

    fn get_token_details(
        &self,
        _session_id: &SessionId,
        _model: &ModelRef,
    ) -> Result<TokenDetails, MeterError> {
        if self.fails {
            return Err(MeterError::EstimateFailed("meter unavailable".into()));
        }
        Ok(self.details.clone())
    }

    fn count_tokens_via_api(
        &self,
        _session_id: &SessionId,
        messages: &[Message],
        _tools: Option<&ToolsContext>,
    ) -> Result<u64, CountTokensError> {
        if self.fails {
            return Err(CountTokensError::ApiUnavailable);
        }
        Ok(messages.len() as u64 * self.api_tokens)
    }
}

/// 把假计量服务发布为当前代次的 `ContextTokenMeterService`。
struct FakeMeterPlugin;

impl Plugin for FakeMeterPlugin {
    type Config = Arc<FakeMeter>;
    type Input = Arc<FakeMeter>;
    type PrepareError = Infallible;
    type ApplyError = ResourceError;

    fn name(&self) -> &str {
        ContextTokenMeterService::NAME
    }

    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(config)
    }

    fn inject(&self, _input: &Self::Input) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(
        &self,
        context: PluginRunContext,
        meter: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        context.provide(Arc::new(ContextTokenMeterService {
            api: Box::new((**meter).clone()),
        }))?;
        Ok(())
    }
}

/// 与附件服务对未登记类型的字符串兜底一致：用户侧附件消息，
/// 单个带 `type` 与 `content` 的附件块；非字符串负载回报无法序列化。
fn string_attachment(attachment: &Attachment) -> Result<Message, SessionWriteError> {
    let Some(text) = attachment.content.downcast_ref::<String>() else {
        return Err(SessionWriteError::SerializationFailed {
            attachment_type: attachment.r#type,
        });
    };
    let kind = serde_json::to_value(attachment.r#type).unwrap_or_default();
    let block = serde_json::json!({
        "type": kind,
        "content": text,
    });
    Ok(attachment_block_message(
        &uuid::Uuid::new_v4().to_string(),
        block,
    ))
}

/// 假序列化注册表：只认非字符串负载（如 `u32`），字符串负载回报"无序列化实现"，
/// 用来验证 context 的委派路径，以及无法序列化的附件被丢弃的路径。
struct NonStringSerializer;

impl ContextAttachmentsApi for NonStringSerializer {
    fn collect_attachments<'a>(
        &'a self,
        _payload: AttachmentCollectPayload,
    ) -> BoxFuture<'a, Vec<Attachment>> {
        Box::pin(async { Vec::new() })
    }

    fn static_attachments(&self, _context: &AttachmentContext) -> Vec<Attachment> {
        Vec::new()
    }

    fn attachment_message(&self, attachment: &Attachment) -> Result<Message, SessionWriteError> {
        let Some(number) = attachment.content.downcast_ref::<u32>() else {
            return Err(SessionWriteError::SerializationFailed {
                attachment_type: attachment.r#type,
            });
        };
        let id = uuid::Uuid::new_v4().to_string();
        Ok(Message {
            id: MessageId(id.clone()),
            uuid: id,
            role: MessageRole::User,
            kind: MessageKind::Attachment,
            content: vec![MessageBlock::Attachment(serde_json::json!({
                "type": attachment.r#type,
                "serialized": number,
            }))],
            timestamp: String::new(),
            model_response_id: None,
            usage: None,
            synthesized: false,
            is_api_error: false,
            stop_reason: None,
            is_persist: true,
            is_mute: false,
            meta: Default::default(),
        })
    }

    fn register_attachment_serialize_service(
        &self,
        _attachment_type: AttachmentType,
        _serializer: Box<dyn AttachmentSerializeService>,
    ) -> Result<(), SessionError> {
        Ok(())
    }

    fn register_static_section(
        &self,
        _name: &str,
        _get_attachment: Arc<StaticAttachmentProvider>,
    ) -> Result<AttachmentSectionHandle, SessionError> {
        Ok(AttachmentSectionHandle { id: 1 })
    }

    fn unregister_static_section(
        &self,
        _handle: AttachmentSectionHandle,
    ) -> Result<(), SessionError> {
        Ok(())
    }
}

/// 把假序列化注册表发布为当前代次的 `ContextAttachmentsService`。
struct FakeAttachmentsPlugin;

impl Plugin for FakeAttachmentsPlugin {
    type Config = ();
    type Input = ();
    type PrepareError = Infallible;
    type ApplyError = ResourceError;

    fn name(&self) -> &str {
        ContextAttachmentsService::NAME
    }

    fn prepare(&self, (): Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(())
    }

    fn inject(&self, _input: &Self::Input) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(
        &self,
        context: PluginRunContext,
        (): &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        context.provide(Arc::new(ContextAttachmentsService {
            api: Box::new(NonStringSerializer),
        }))?;
        Ok(())
    }
}

/// 只提供请求级静态段的附件服务：静态段为一条文本附件，按字符串附件的形态序列化。
struct StaticAttachments;

impl ContextAttachmentsApi for StaticAttachments {
    fn collect_attachments<'a>(
        &'a self,
        _payload: AttachmentCollectPayload,
    ) -> BoxFuture<'a, Vec<Attachment>> {
        Box::pin(async { Vec::new() })
    }

    fn static_attachments(&self, _context: &AttachmentContext) -> Vec<Attachment> {
        vec![Attachment {
            r#type: AttachmentType::File,
            content: Arc::new("static".to_string()),
        }]
    }

    fn attachment_message(&self, attachment: &Attachment) -> Result<Message, SessionWriteError> {
        string_attachment(attachment)
    }

    fn register_attachment_serialize_service(
        &self,
        _attachment_type: AttachmentType,
        _serializer: Box<dyn AttachmentSerializeService>,
    ) -> Result<(), SessionError> {
        Ok(())
    }

    fn register_static_section(
        &self,
        _name: &str,
        _get_attachment: Arc<StaticAttachmentProvider>,
    ) -> Result<AttachmentSectionHandle, SessionError> {
        Ok(AttachmentSectionHandle { id: 1 })
    }

    fn unregister_static_section(
        &self,
        _handle: AttachmentSectionHandle,
    ) -> Result<(), SessionError> {
        Ok(())
    }
}

struct StaticAttachmentsPlugin;

impl Plugin for StaticAttachmentsPlugin {
    type Config = ();
    type Input = ();
    type PrepareError = Infallible;
    type ApplyError = ResourceError;

    fn name(&self) -> &str {
        ContextAttachmentsService::NAME
    }

    fn prepare(&self, (): Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(())
    }

    fn inject(&self, _input: &Self::Input) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(
        &self,
        context: PluginRunContext,
        (): &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        context.provide(Arc::new(ContextAttachmentsService {
            api: Box::new(StaticAttachments),
        }))?;
        Ok(())
    }
}

/// 同时提供静态段与组装期收集的附件服务：静态段为 `static`，组装期收集为 `assembled`，
/// 并记录组装期看到的窗口上限。
struct StaticAndAssembledAttachments {
    seen: Arc<Mutex<Option<(u64, u64, u64)>>>,
}

impl StaticAndAssembledAttachments {
    fn file(text: &str) -> Attachment {
        Attachment {
            r#type: AttachmentType::ChangedFiles,
            content: Arc::new(text.to_string()),
        }
    }
}

impl ContextAttachmentsApi for StaticAndAssembledAttachments {
    fn collect_attachments<'a>(
        &'a self,
        payload: AttachmentCollectPayload,
    ) -> BoxFuture<'a, Vec<Attachment>> {
        Box::pin(async move {
            if let AttachmentCollectPhase::ContextAssembly {
                context_window,
                max_input,
                max_output,
            } = payload.phase
            {
                *self.seen.lock().unwrap() = Some((context_window, max_input, max_output));
            }
            vec![Self::file("assembled")]
        })
    }

    fn static_attachments(&self, _context: &AttachmentContext) -> Vec<Attachment> {
        vec![Self::file("static")]
    }

    fn attachment_message(&self, attachment: &Attachment) -> Result<Message, SessionWriteError> {
        string_attachment(attachment)
    }

    fn register_attachment_serialize_service(
        &self,
        _attachment_type: AttachmentType,
        _serializer: Box<dyn AttachmentSerializeService>,
    ) -> Result<(), SessionError> {
        Ok(())
    }

    fn register_static_section(
        &self,
        _name: &str,
        _get_attachment: Arc<StaticAttachmentProvider>,
    ) -> Result<AttachmentSectionHandle, SessionError> {
        Ok(AttachmentSectionHandle { id: 1 })
    }

    fn unregister_static_section(
        &self,
        _handle: AttachmentSectionHandle,
    ) -> Result<(), SessionError> {
        Ok(())
    }
}

struct StaticAndAssembledPlugin;

impl Plugin for StaticAndAssembledPlugin {
    type Config = Arc<Mutex<Option<(u64, u64, u64)>>>;
    type Input = Arc<Mutex<Option<(u64, u64, u64)>>>;
    type PrepareError = Infallible;
    type ApplyError = ResourceError;

    fn name(&self) -> &str {
        ContextAttachmentsService::NAME
    }

    fn prepare(&self, seen: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(seen)
    }

    fn inject(&self, _input: &Self::Input) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(
        &self,
        context: PluginRunContext,
        seen: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        context.provide(Arc::new(ContextAttachmentsService {
            api: Box::new(StaticAndAssembledAttachments {
                seen: Arc::clone(seen),
            }),
        }))?;
        Ok(())
    }
}

/// 只对 `create_session` 返回 `AlreadyExists` 的会话服务：`open_session` 如实回报会话不存在，
/// 其余入口不属于本用例，一律报不可用。
#[derive(Clone)]
struct AlreadyExistsSession;

fn unused_session_entry() -> SessionError {
    SessionError::Internal("test session does not use this entry point".into())
}

fn unused_write() -> MessageWriteError {
    MessageWriteError::Internal("test session does not use this entry point".into())
}

impl SessionApi for AlreadyExistsSession {
    fn create_session(
        &self,
        _params: CreateSessionParams,
    ) -> BoxFuture<'_, Result<SessionHandle, SessionError>> {
        Box::pin(async { Err(SessionError::AlreadyExists) })
    }

    fn open_session<'a>(
        &'a self,
        _session_id: &'a SessionId,
        _cwd: Option<PathBuf>,
    ) -> BoxFuture<'a, Result<SessionHandle, SessionError>> {
        Box::pin(async { Err(SessionError::NotFound) })
    }

    fn get_cwd(&self, _session_id: &SessionId) -> Result<PathBuf, SessionError> {
        Err(unused_session_entry())
    }

    fn change_cwd(
        &self,
        _session_id: &SessionId,
        _target_dir: PathBuf,
    ) -> Result<PathBuf, SessionError> {
        Err(unused_session_entry())
    }

    fn delete_session<'a>(
        &'a self,
        _session_id: &'a SessionId,
    ) -> BoxFuture<'a, Result<(), SessionError>> {
        Box::pin(async { Err(unused_session_entry()) })
    }

    fn close_session<'a>(
        &'a self,
        _session_id: &'a SessionId,
    ) -> BoxFuture<'a, Result<CloseReport, SessionError>> {
        Box::pin(async { Err(unused_session_entry()) })
    }

    fn list_sessions(
        &self,
        _params: ListSessionsParams,
    ) -> BoxFuture<'_, Result<Vec<SessionResponse>, SessionError>> {
        Box::pin(async { Err(unused_session_entry()) })
    }

    fn get_session<'a>(
        &'a self,
        _session_id: &'a SessionId,
    ) -> BoxFuture<'a, Result<SessionResponse, SessionError>> {
        Box::pin(async { Err(unused_session_entry()) })
    }

    fn agentic_session_search<'a>(
        &'a self,
        _query: &'a str,
        _logs: &'a [SessionLogEntry],
        _signal: Option<CancellationToken>,
    ) -> BoxFuture<'a, Result<Vec<SessionLogEntry>, SessionError>> {
        Box::pin(async { Err(unused_session_entry()) })
    }

    fn check_cross_project_resume(
        &self,
        _session_id: &SessionId,
        _new_cwd: &std::path::Path,
    ) -> Result<CrossProjectResumeResult, SessionError> {
        Err(unused_session_entry())
    }

    fn export_session<'a>(
        &'a self,
        _session_id: &'a SessionId,
        _filename: Option<&'a str>,
    ) -> BoxFuture<'a, Result<ExportResponse, SessionError>> {
        Box::pin(async { Err(unused_session_entry()) })
    }

    fn get_session_messages(
        &self,
        _session_id: &SessionId,
        _revision: Option<&MessageRevision>,
    ) -> Result<MessageView, SessionError> {
        Err(unused_session_entry())
    }

    fn append_message<'a>(
        &'a self,
        _session_id: &'a SessionId,
        _message: Message,
        _expected_revision: Option<MessageRevision>,
    ) -> BoxFuture<'a, Result<AppendReceipt, AppendMessageError>> {
        Box::pin(async { Err(AppendMessageError::Write(unused_write())) })
    }

    fn replace_message<'a>(
        &'a self,
        _session_id: &'a SessionId,
        _range: MessageRange,
        _messages: Vec<Message>,
        _expected_revision: Option<MessageRevision>,
    ) -> BoxFuture<'a, Result<AppendReceipt, ReplaceMessageError>> {
        Box::pin(async { Err(ReplaceMessageError::Write(unused_write())) })
    }

    fn insert_message<'a>(
        &'a self,
        _session_id: &'a SessionId,
        _before_message_id: Option<MessageId>,
        _messages: Vec<Message>,
        _expected_revision: Option<MessageRevision>,
    ) -> BoxFuture<'a, Result<AppendReceipt, InsertMessageError>> {
        Box::pin(async { Err(InsertMessageError::Write(unused_write())) })
    }

    fn delete_message<'a>(
        &'a self,
        _session_id: &'a SessionId,
        _range: MessageRange,
        _expected_revision: Option<MessageRevision>,
    ) -> BoxFuture<'a, Result<AppendReceipt, DeleteMessageError>> {
        Box::pin(async { Err(DeleteMessageError::Write(unused_write())) })
    }

    fn rewind_message<'a>(
        &'a self,
        _session_id: &'a SessionId,
        _message_id: MessageId,
        _expected_revision: Option<MessageRevision>,
    ) -> BoxFuture<'a, Result<AppendReceipt, RewindMessageError>> {
        Box::pin(async { Err(RewindMessageError::Write(unused_write())) })
    }

    fn reset_messages<'a>(
        &'a self,
        _session_id: &'a SessionId,
    ) -> BoxFuture<'a, Result<SessionInfo, ResetMessagesError>> {
        Box::pin(async { Err(ResetMessagesError(unused_write())) })
    }
}

/// 把 `AlreadyExistsSession` 发布为当前代次的 `SessionService`。
struct AlreadyExistsSessionPlugin;

impl Plugin for AlreadyExistsSessionPlugin {
    type Config = ();
    type Input = ();
    type PrepareError = Infallible;
    type ApplyError = ResourceError;

    fn name(&self) -> &str {
        SessionService::NAME
    }

    fn prepare(&self, (): Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(())
    }

    fn inject(&self, _input: &Self::Input) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(
        &self,
        context: PluginRunContext,
        (): &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        context.provide(Arc::new(SessionService {
            api: Box::new(AlreadyExistsSession),
        }))?;
        Ok(())
    }
}

/// 轮询等待会话被事件补登记（`emit` 不等待异步监听尾部）。
async fn wait_registered(context: &Arc<ContextService>, session_id: &SessionId) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while context
        .api
        .get_session_context(session_id)
        .await
        .unwrap()
        .is_none()
    {
        assert!(
            Instant::now() < deadline,
            "timed out waiting for {session_id} to be registered"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// 轮询等待会话被关闭事件撤销登记（`emit` 不等待异步监听尾部）。
async fn wait_unregistered(context: &Arc<ContextService>, session_id: &SessionId) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while context
        .api
        .get_session_context(session_id)
        .await
        .unwrap()
        .is_some()
    {
        assert!(
            Instant::now() < deadline,
            "timed out waiting for {session_id} to be unregistered"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

#[path = "codeagent_context/hooks.rs"]
mod hooks;
#[path = "codeagent_context/query.rs"]
mod query;
#[path = "codeagent_context/report.rs"]
mod report;
#[path = "codeagent_context/request.rs"]
mod request;
#[path = "codeagent_context/session.rs"]
mod session;
