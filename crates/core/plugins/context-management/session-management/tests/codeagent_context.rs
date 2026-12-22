//! `context` 插件经真实 Cordis 运行时挂载后的行为：会话上下文句柄生命周期与请求上下文组装。
//!
//! `SessionService` 由共享的 `FakeSessionPlugin` 提供；`ContextPromptService` 由本文件内的
//! `FakePromptPlugin` 提供，不依赖并行开发中的 context-prompt 插件。

use codeagent_plugin_session_management::ContextServiceSnapshot;
use codeagent_plugin_session_management::codeagent::event_envelope::unpack;
use context_management_contracts::session::MessageExt;
use context_management_contracts::session::{ConversationMessageExt, MessageHeadExt};
mod support;

use support::agent_runtime_events::stage_event;
use support::env_lock::env_lock;
use support::prompt::{FakePrompt, FakePromptPlugin};

use std::collections::HashMap;
use std::convert::Infallible;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use agent_runtime_contracts::TurnAdmissionScope;
use agent_runtime_contracts::execution_and_scheduling::ids::RunId;

use agent_runtime_contracts::execution_and_scheduling::runtime::AgentIdentity;

use agent_runtime_contracts::execution_and_scheduling::{Phase, PhaseResult};

use agent_runtime_contracts::services::execution_and_scheduling::events::LoopStageEvent;
use agent_runtime_contracts::services::execution_and_scheduling::{
    LoopStage, LoopStageNotification,
};
use codeagent_plugin_session_management::plugin::codeagent::context::{
    ContextPlugin, ContextPluginConfig,
};
use context_management_contracts::BoxFuture;
use context_management_contracts::DecisionAction;
use context_management_contracts::QuerySource;
use context_management_contracts::ToolCallId;
use context_management_contracts::ToolCatalogService;
use context_management_contracts::context::context_attachments::{
    AttachmentCollectPayload, AttachmentCollectPhase, AttachmentSectionHandle,
    AttachmentSerializeService, StaticAttachmentProvider, attachment_subtype,
};
use context_management_contracts::context::context_token_meter::{
    AgentTokenDetail, AttachmentEstimator, CategoryOpts, ContextTokenMeterApi, ContextWindowLimits,
    CountTokensError, McpToolTokenDetail, MemoryFileTokenDetail, MeterError, SkillTokenDetail,
    TokenCategory, TokenDetails, TokenEstimate,
};
use context_management_contracts::context::context_usage::{ContextUsage, ContextUsageEvent};
use context_management_contracts::context::service::{
    ContextAttachmentsService, ContextPostContextEvent, ContextPreContextEvent, ContextService,
    ContextTokenMeterService,
};
use context_management_contracts::context::{
    AttachmentContext, ContextAttachmentsApi, ContextCommandArgs, NormalizedTokenUsage,
    PostContextDecision, PostContextPayload, PreContextDecision, PreContextPayload, RequestContext,
    RequestContextOption, SystemMessageEdit, ViewError, parse_context_command,
};
use context_management_contracts::session::service::session_meta_cwd::events::SessionCwdChangeEvent;
use context_management_contracts::session::service::{
    SessionClosedEvent, SessionCreatedEvent, SessionDeletedEvent, SessionService,
    SessionStateRestoredEvent,
};
use context_management_contracts::session::session_meta_cwd::{
    CwdChangeKind, SessionCwdChangePayload,
};
use context_management_contracts::session::{
    AppendMessageError, AttachmentMessage, AttachmentMessageExt, BoundaryMessage, CloseReport,
    ConversationMessage, CreateSessionParams, CrossProjectResumeResult, DeleteMessageError,
    ExportResponse, InsertMessageError, ListSessionsParams, Message, MessageBlock, MessageHead,
    MessageId, MessageRange, MessageRevision, MessageView, MessageWriteError, ParentType,
    ReplaceMessageError, ResetMessagesError, RewindMessageError, SessionApi, SessionCloseReason,
    SessionClosedPayload, SessionCreatedPayload, SessionDeletedPayload, SessionError,
    SessionHandle, SessionInfo, SessionLogEntry, SessionResponse, SessionRestoreSource,
    SessionStateRestoredPayload,
};
use context_management_contracts::transcript::AppendReceipt;
use context_management_contracts::{
    EventEnvelope, ToolCatalogApi, ToolCatalogError, session_facts_tags,
};
use cordis_plugin_sdk::{
    CallbackError, Context, Event, FiberHandle, InjectSpec, Listener, ListenerOptions, Plugin,
    PluginRunContext, ResourceError, Runtime, Service, sdk::FunctionPlugin,
};
use core_contracts::CancellationToken;
use core_contracts::ModelRef;
use core_contracts::ModelRole;
use core_contracts::ModelRouteScope;
use core_contracts::SessionId;
use core_contracts::TurnId;
use model_access_contracts::inference::{
    AdapterMessage, ContentBlock, MessageContent, Role, SystemBlock, ToolSchema,
};
use model_access_contracts::{ModelSelectionBackend, ModelSelectionError, SessionModelChoice};
use model_selection_contracts::services::ModelSelector;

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
    root.plugin(ContextPlugin, ContextPluginConfig::default())
        .await
        .unwrap();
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
    root.plugin(ContextPlugin, ContextPluginConfig::default())
        .await
        .unwrap();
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

/// 测试用的附件提供方类型 `changed_files`：替身为它登记文本序列化服务，字符串正文按文本发给模型，
/// 非字符串正文不发给模型。
const CHANGED_FILES: &str = "changed_files";

/// 测试消息的消息头：`id` 同时作为消息 ID 与 `uuid`，`timestamp` 留空；消息会写入转录、
/// 让上层感知。
fn test_head(id: &str) -> MessageHead {
    MessageHead {
        id: MessageId(id.into()),
        uuid: id.into(),
        is_persist: true,
        ..MessageHead::new()
    }
}

/// 会话消息体：本文件的会话消息都是 system / user / assistant / tool 消息，一定取得到。
fn body(message: &mut Message) -> &mut ConversationMessage {
    message.conversation_mut().expect("conversation message")
}

/// 指定内容块的会话消息；`wrap` 是 `Message` 的变体构造函数（如 `Message::User`）。
fn conversation_message(
    id: &str,
    wrap: fn(ConversationMessage) -> Message,
    content: Vec<MessageBlock>,
) -> Message {
    let mut message = ConversationMessage::new(content);
    message.head = test_head(id);
    wrap(message)
}

/// 只含一段文本 `t` 的会话消息。
fn msg(id: &str, wrap: fn(ConversationMessage) -> Message) -> Message {
    conversation_message(id, wrap, vec![MessageBlock::Text { text: "t".into() }])
}

/// 请求级文本附件：提供方类型 `changed_files`，正文是一段文本。
fn attachment(text: &str) -> AttachmentMessage {
    AttachmentMessage::new(CHANGED_FILES, serde_json::json!(text))
}

/// 没有文本正文的附件：提供方类型 `changed_files`，元数据是一个数字。
fn opaque_attachment() -> AttachmentMessage {
    AttachmentMessage::new(CHANGED_FILES, serde_json::json!(42_u32))
}

/// 只含一个指定块的会话消息。
fn block_message(
    id: &str,
    wrap: fn(ConversationMessage) -> Message,
    block: MessageBlock,
) -> Message {
    conversation_message(id, wrap, vec![block])
}

/// 会话里的附件消息：只带提供方类型与元数据（与附件服务写会话时的形态一致）。
fn session_attachment_message(id: &str, subtype: &str, content: serde_json::Value) -> Message {
    Message::Attachment(AttachmentMessage {
        head: test_head(id),
        subtype: subtype.to_owned(),
        content,
        part_kind: None,
    })
}

/// 指定文本的消息：用于计量与分项分解的确定性断言。
fn msg_with_text(id: &str, wrap: fn(ConversationMessage) -> Message, text: &str) -> Message {
    conversation_message(
        id,
        wrap,
        vec![MessageBlock::Text {
            text: text.to_owned(),
        }],
    )
}

/// 字符串内容的附件给模型的消息：一条用户侧文本；空串或非字符串内容转换失败
/// （与自留项登记的文本序列化服务一致）。
fn text_model_message(attachment: &AttachmentMessage) -> Result<AdapterMessage, SessionError> {
    attachment
        .content
        .as_str()
        .filter(|text| !text.is_empty())
        .map(|text| AdapterMessage {
            role: Role::User,
            content: MessageContent::Text(text.to_owned()),
        })
        .ok_or_else(|| {
            SessionError::InvalidInput(format!(
                "attachment subtype {:?} has no text content",
                attachment.subtype
            ))
        })
}

/// 测试里文本附件的序列化服务：字符串正文作为一条用户侧文本发给模型。
struct TextSerializer;

impl AttachmentSerializeService for TextSerializer {
    fn serialize_attachment(
        &self,
        attachment: &AttachmentMessage,
    ) -> Result<AdapterMessage, SessionError> {
        text_model_message(attachment)
    }
}

/// 附件服务替身共用的序列化服务登记表：登记按提供方类型去重，转换时按提供方类型查表，
/// 没有登记的服务时转换失败。
#[derive(Clone, Default)]
struct SerializerTable(Arc<Mutex<HashMap<String, Arc<dyn AttachmentSerializeService>>>>);

impl SerializerTable {
    /// 一开始就为 `subtypes` 登记好文本序列化服务的登记表（替身同时是这些附件的提供方）。
    fn with_text(subtypes: &[&str]) -> Self {
        let table = Self::default();
        for subtype in subtypes {
            table
                .register(subtype, Box::new(TextSerializer))
                .expect("a fresh table accepts the registration");
        }
        table
    }

    fn register(
        &self,
        subtype: &str,
        service: Box<dyn AttachmentSerializeService>,
    ) -> Result<(), SessionError> {
        let mut table = self.0.lock().unwrap();
        if table.contains_key(subtype) {
            return Err(SessionError::InvalidInput(
                "serializer already registered".to_owned(),
            ));
        }
        table.insert(subtype.to_owned(), Arc::from(service));
        Ok(())
    }

    fn serialize_attachment(
        &self,
        attachment: &AttachmentMessage,
    ) -> Result<AdapterMessage, SessionError> {
        self.0
            .lock()
            .unwrap()
            .get(&attachment.subtype)
            .cloned()
            .ok_or_else(|| {
                SessionError::InvalidInput(format!(
                    "no serializer registered for attachment subtype {:?}",
                    attachment.subtype
                ))
            })?
            .serialize_attachment(attachment)
    }
}

fn tool() -> ToolSchema {
    tool_schema()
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
    assert_adapter_text_message(message, Role::User, text);
}

/// 会话消息在 `RequestContext.messages` 中应取的角色：助手消息保留助手角色，
/// system / user / tool 消息都是用户侧。
fn adapter_role(message: &Message) -> Role {
    match message {
        Message::Assistant(_) => Role::Assistant,
        _ => Role::User,
    }
}

/// 会话消息在 `RequestContext.messages` 中的形态：角色按 [`adapter_role`]，文本块原样带出。
/// `msg()` 生成的消息都是单个文本块。
fn assert_adapter_text_message(message: &AdapterMessage, role: Role, text: &str) {
    assert_eq!(message.role, role);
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
        assert_adapter_text_message(message, adapter_role(original), "t");
    }
    assert_eq!(request.revision.revision_id, fake.revision().to_string());
    assert_eq!(request.model, model());
    assert!(request.tools.is_empty());
}

/// 假工具目录：固定返回构造时给定的工具清单，并记录每次查询收到的会话与模型。
struct FakeCatalog {
    tools: Vec<ToolSchema>,
    received: Arc<Mutex<Vec<(SessionId, ModelRef)>>>,
}

impl ToolCatalogApi for FakeCatalog {
    fn list_tools<'a>(
        &'a self,
        session_id: &'a SessionId,
        _agent: Option<&'a AgentIdentity>,
        model: &'a ModelRef,
    ) -> context_management_contracts::BoxFuture<'a, Result<Vec<ToolSchema>, ToolCatalogError>>
    {
        self.received
            .lock()
            .unwrap()
            .push((session_id.clone(), model.clone()));
        let tools = self.tools.clone();
        Box::pin(async move { Ok(tools) })
    }
}

/// 发布假工具目录所需的工具清单与记录槽。
struct FakeCatalogConfig {
    tools: Vec<ToolSchema>,
    received: Arc<Mutex<Vec<(SessionId, ModelRef)>>>,
}

impl FakeCatalogConfig {
    fn new(tools: Vec<ToolSchema>, received: Arc<Mutex<Vec<(SessionId, ModelRef)>>>) -> Self {
        Self { tools, received }
    }
}

/// 把工具清单发布为当前代次的 `ToolCatalogService`。
struct FakeCatalogPlugin;

impl Plugin for FakeCatalogPlugin {
    type Config = FakeCatalogConfig;
    type Input = FakeCatalogConfig;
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
        config: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        context.provide(Arc::new(ToolCatalogService {
            api: Box::new(FakeCatalog {
                tools: config.tools.clone(),
                received: Arc::clone(&config.received),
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
        tools: &[ToolSchema],
        _model: &ModelRef,
        _input_only: bool,
    ) -> Result<u64, MeterError> {
        if self.fails {
            return Err(MeterError::EstimateFailed("meter unavailable".into()));
        }
        if messages.is_empty() {
            return Ok(tools.len() as u64 * self.tool_tokens);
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

    fn estimate_tools(&self, tools: &[ToolSchema], _model: &ModelRef) -> Result<u64, MeterError> {
        if self.fails {
            return Err(MeterError::EstimateFailed("meter unavailable".into()));
        }
        Ok(tools.len() as u64 * self.tool_tokens)
    }

    fn estimate_attachment(
        &self,
        _attachment: &AttachmentMessage,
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
        _tools: Option<&[ToolSchema]>,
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

/// 任意会话都解析到给定模型的选模假件。
struct FixedSelection {
    model: ModelRef,
}

impl ModelSelectionBackend for FixedSelection {
    fn current(
        &self,
        _session_id: &str,
        _scope: TurnAdmissionScope<'_>,
    ) -> Result<SessionModelChoice, ModelSelectionError> {
        Ok(SessionModelChoice {
            model: self.model.clone(),
            stored: None,
            revision: None,
        })
    }

    fn select_for_session(
        &self,
        _session_id: &str,
        _scope: TurnAdmissionScope<'_>,
        _model: &ModelRef,
    ) -> Result<(), ModelSelectionError> {
        Ok(())
    }

    fn restore_default(
        &self,
        _session_id: &str,
        _scope: TurnAdmissionScope<'_>,
    ) -> Result<ModelRef, ModelSelectionError> {
        Ok(self.model.clone())
    }

    fn resolve_role(
        &self,
        _role: ModelRole,
        _session_id: Option<&str>,
        _scope: Option<TurnAdmissionScope<'_>>,
    ) -> Result<ModelRef, ModelSelectionError> {
        Ok(self.model.clone())
    }

    fn default_preference(
        &self,
        _scope: TurnAdmissionScope<'_>,
    ) -> Result<Option<ModelRef>, ModelSelectionError> {
        Ok(Some(self.model.clone()))
    }

    fn set_default(
        &self,
        _scope: TurnAdmissionScope<'_>,
        _model: Option<&ModelRef>,
    ) -> Result<(), ModelSelectionError> {
        Ok(())
    }

    fn initial_model(
        &self,
        _scope: TurnAdmissionScope<'_>,
    ) -> Result<ModelRef, ModelSelectionError> {
        Ok(self.model.clone())
    }

    fn initial_model_for(
        &self,
        _scope: TurnAdmissionScope<'_>,
        _routes: &ModelRouteScope,
    ) -> Result<ModelRef, ModelSelectionError> {
        Ok(self.model.clone())
    }
}

/// 把固定选模服务发布为当前代次的 `ModelSelector`。
struct FixedSelectorPlugin;

impl Plugin for FixedSelectorPlugin {
    type Config = Arc<ModelSelector>;
    type Input = Arc<ModelSelector>;
    type PrepareError = Infallible;
    type ApplyError = ResourceError;

    fn name(&self) -> &str {
        ModelSelector::NAME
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
        selector: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        context.provide(Arc::clone(selector))?;
        Ok(())
    }
}

/// 用量用例共用的 API usage：输入 12、输出 3、缓存写入 5、缓存命中 4。
fn api_usage() -> NormalizedTokenUsage {
    NormalizedTokenUsage {
        input_tokens: 12,
        output_tokens: 3,
        cache_creation_input_tokens: 5,
        cache_read_input_tokens: 4,
    }
}

/// 带 API usage 的助手消息：`session-management/context/usage` 以它判定本轮是否有新的模型用量。
fn usage_message(id: &str, usage: NormalizedTokenUsage) -> Message {
    let mut message = msg(id, Message::Assistant);
    body(&mut message).usage = Some(usage);
    message
}

/// 同一次运行里的轮次阶段通知。
fn loop_stage(session: &SessionId, stage: LoopStage) -> LoopStageNotification {
    LoopStageNotification {
        session_id: session.clone(),
        run_id: RunId::new("r"),
        turn_id: Some(TurnId::new("r/1")),
        stage,
    }
}

/// 像运行时一样发布一次轮次阶段通知。
fn emit_stage(root: &Context, notification: LoopStageNotification) {
    root.emit::<LoopStageEvent>(stage_event(notification))
        .unwrap();
}

/// 挂上计量假件与固定选模服务后启动 `ContextPlugin`，并订阅 `session-management/context/usage`。
/// 返回已收到的用量事件；订阅句柄须存活到断言结束。
async fn mounted_for_usage(
    fake: Arc<support::FakeSession>,
    meter: Arc<FakeMeter>,
) -> (
    (Runtime, Context, Arc<ContextService>),
    Arc<Mutex<Vec<(SessionId, ContextUsage)>>>,
    FiberHandle,
) {
    let mounted = mounted_with_setup(
        Arc::clone(&fake),
        FakePrompt::new("SYS"),
        |root| async move {
            root.plugin(FakeMeterPlugin, meter).await.unwrap();
            root.plugin(
                FixedSelectorPlugin,
                Arc::new(ModelSelector::new(FixedSelection {
                    model: support::model_ref("model-a"),
                })),
            )
            .await
            .unwrap();
        },
    )
    .await;
    let seen = Arc::new(Mutex::new(Vec::new()));
    let hook = subscribe(
        &mounted.1,
        Listener::<ContextUsageEvent>::sync({
            let seen = Arc::clone(&seen);
            move |_, usage| {
                let (session_id, usage) = unpack(usage);
                seen.lock().unwrap().push((session_id, usage));
                Ok(())
            }
        }),
    )
    .await;
    (mounted, seen, hook)
}

/// 轮次结束发布 `session-management/context/usage`：输入/输出/缓存取自本轮新落库的 API usage，缓存用量是缓存
/// 写入与命中之和；估算总量走 token meter 的上下文总量口径，按整份消息序列估算（假件按
/// 每条 7 个 token 计，本轮新增的回复也在其中）。
#[tokio::test]
async fn turn_end_publishes_context_usage() {
    let fake = Arc::new(support::FakeSession::new());
    let session = SessionId::from("s");
    fake.register(&session);
    fake.set_messages(vec![msg("m1", Message::User)]);
    let meter = Arc::new(FakeMeter::working(7, 0, 0, 200_000).with_last_usage(api_usage()));
    let ((runtime, root, _service), seen, _hook) =
        mounted_for_usage(Arc::clone(&fake), meter).await;

    emit_stage(&root, loop_stage(&session, LoopStage::TurnStart));
    // 本轮的模型回复在轮次结束前落库。
    fake.set_messages(vec![
        msg("m1", Message::User),
        usage_message("m2", api_usage()),
    ]);
    emit_stage(&root, loop_stage(&session, LoopStage::TurnEnd));
    tokio::time::sleep(Duration::from_millis(20)).await;

    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].0, session);
    assert_eq!(seen[0].1.input_usage, 12);
    assert_eq!(seen[0].1.output_usage, 3);
    assert_eq!(seen[0].1.cache_usage, 9);
    assert_eq!(seen[0].1.estimate_total_usage, 14);
    // 窗口上限取自计量服务的有效窗口（模型服务不可用时回退计量服务）。
    assert_eq!(seen[0].1.context_window, 200_000);
    drop(seen);
    drop(runtime);
}

/// 目录切换后用量增量的标签跟随新目录，父会话事实保持不变。
#[tokio::test]
async fn context_usage_tags_follow_cwd_change() {
    let fake = Arc::new(support::FakeSession::new());
    let session = SessionId::from("s");
    fake.register(&session);
    fake.set_messages(vec![msg("m1", Message::User)]);
    let meter = Arc::new(FakeMeter::working(7, 0, 0, 200_000).with_last_usage(api_usage()));
    let ((runtime, root, _service), _seen, _usage_hook) =
        mounted_for_usage(Arc::clone(&fake), meter).await;
    let seen_tags: Arc<Mutex<Vec<Option<std::collections::BTreeMap<String, String>>>>> =
        Arc::new(Mutex::new(vec![]));
    let tags = Arc::clone(&seen_tags);
    let _tags_hook = subscribe(
        &root,
        Listener::<ContextUsageEvent>::sync(move |_, envelope| {
            tags.lock().unwrap().push(envelope.meta.tags.clone());
            Ok(())
        }),
    )
    .await;

    let from = PathBuf::from("/proj");
    let to = PathBuf::from("/moved");
    let parent = SessionId::from("parent");
    root.parallel::<SessionCreatedEvent>(
        EventEnvelope::new(
            "0192f0a1-7c3b-7cc8-9d2e-5a4f1b0c8e01",
            SessionCreatedEvent::NAME,
            "2026-12-17T00:00:00.000Z",
            SessionCreatedPayload {
                cwd: from.clone(),
                params: Default::default(),
                parent_session_id: Some(parent),
                parent_type: ParentType::Parent,
            },
        )
        .with_session_id(session.as_str()),
    )
    .await
    .unwrap();
    root.parallel::<SessionCwdChangeEvent>(
        EventEnvelope::new(
            "0192f0a1-7c3b-7cc8-9d2e-5a4f1b0c8e02",
            SessionCwdChangeEvent::NAME,
            "2026-12-17T00:00:01.000Z",
            SessionCwdChangePayload {
                kind: CwdChangeKind::SessionDirectory,
                previous_directory: from,
                directory: to.clone(),
                trusted: true,
            },
        )
        .with_session_id(session.as_str()),
    )
    .await
    .unwrap();

    emit_stage(&root, loop_stage(&session, LoopStage::TurnStart));
    fake.set_messages(vec![
        msg("m1", Message::User),
        usage_message("m2", api_usage()),
    ]);
    emit_stage(&root, loop_stage(&session, LoopStage::TurnEnd));
    tokio::time::sleep(Duration::from_millis(20)).await;

    let seen = seen_tags.lock().unwrap();
    assert_eq!(seen.len(), 1);
    let tags = seen[0].as_ref().expect("usage envelope carries tags");
    assert_eq!(
        tags.get(session_facts_tags::DIRECTORY).map(String::as_str),
        Some("/moved")
    );
    assert_eq!(
        tags.get(session_facts_tags::PARENT_SESSION_ID)
            .map(String::as_str),
        Some("parent")
    );
    drop(seen);
    drop(runtime);
}

/// 本轮没有新的 API usage 时不发布：上一轮的用量仍在消息里，但不能当作本轮的再发一次。
#[tokio::test]
async fn turn_end_without_new_api_usage_does_not_publish() {
    let fake = Arc::new(support::FakeSession::new());
    let session = SessionId::from("s");
    fake.register(&session);
    let previous = vec![usage_message("m1", api_usage())];
    fake.set_messages(previous.clone());
    let meter = Arc::new(FakeMeter::working(7, 0, 0, 200_000).with_last_usage(api_usage()));
    let ((runtime, root, _service), seen, _hook) =
        mounted_for_usage(Arc::clone(&fake), meter).await;

    emit_stage(&root, loop_stage(&session, LoopStage::TurnStart));
    // 本轮没有模型回复：消息序列与开始时相同。
    fake.set_messages(previous);
    emit_stage(&root, loop_stage(&session, LoopStage::TurnEnd));
    tokio::time::sleep(Duration::from_millis(20)).await;

    assert!(seen.lock().unwrap().is_empty());
    drop(runtime);
}

/// 还没有 API usage 时不发布：全零通知只会让客户端误以为用量已知。
#[tokio::test]
async fn turn_end_without_api_usage_does_not_publish() {
    let fake = Arc::new(support::FakeSession::new());
    let session = SessionId::from("s");
    fake.register(&session);
    fake.set_messages(vec![msg("m1", Message::Assistant)]);
    let meter = Arc::new(FakeMeter::working(7, 0, 0, 200_000));
    let ((runtime, root, _service), seen, _hook) =
        mounted_for_usage(Arc::clone(&fake), meter).await;

    emit_stage(&root, loop_stage(&session, LoopStage::TurnStart));
    emit_stage(&root, loop_stage(&session, LoopStage::TurnEnd));
    tokio::time::sleep(Duration::from_millis(20)).await;

    assert!(seen.lock().unwrap().is_empty());
    drop(runtime);
}

/// 没有看到本轮开始时不发布：缺少开始时的锚点，无法判定用量是否属于本轮。
#[tokio::test]
async fn turn_end_without_turn_start_does_not_publish() {
    let fake = Arc::new(support::FakeSession::new());
    let session = SessionId::from("s");
    fake.register(&session);
    fake.set_messages(vec![usage_message("m1", api_usage())]);
    let meter = Arc::new(FakeMeter::working(7, 0, 0, 200_000).with_last_usage(api_usage()));
    let ((runtime, root, _service), seen, _hook) =
        mounted_for_usage(Arc::clone(&fake), meter).await;

    emit_stage(&root, loop_stage(&session, LoopStage::TurnEnd));
    tokio::time::sleep(Duration::from_millis(20)).await;

    assert!(seen.lock().unwrap().is_empty());
    drop(runtime);
}

/// 一律不发给模型的附件服务：没有静态段，组装期不收集，每条附件消息的转换都失败。
/// 用来验证 context 的委派路径：附件是否进入请求完全以附件服务的转换结果为准，
/// 转换失败的附件直接丢弃，context 不再自行兜底。
struct DecliningAttachments;

impl ContextAttachmentsApi for DecliningAttachments {
    fn collect_attachments<'a>(
        &'a self,
        _payload: AttachmentCollectPayload,
    ) -> BoxFuture<'a, Result<Vec<AttachmentMessage>, SessionError>> {
        Box::pin(async { Ok(Vec::new()) })
    }

    fn static_attachments(
        &self,
        _context: &AttachmentContext,
    ) -> Result<Vec<AttachmentMessage>, SessionError> {
        Ok(Vec::new())
    }

    fn serialize_attachment(
        &self,
        _session_id: &SessionId,
        _attachment: &AttachmentMessage,
    ) -> Result<AdapterMessage, SessionError> {
        Err(SessionError::InvalidInput(
            "the fake attachment service declines every attachment".to_owned(),
        ))
    }

    fn register_attachment_serialize_service(
        &self,
        _subtype: &str,
        _service: Box<dyn AttachmentSerializeService>,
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

/// 把一律不发给模型的附件服务发布为当前代次的 `ContextAttachmentsService`。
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
            api: Box::new(DecliningAttachments),
        }))?;
        Ok(())
    }
}

/// 只提供请求级静态段的附件服务：静态段为一条文本附件；替身同时是它的提供方，已为它的
/// 提供方类型登记文本序列化服务。
struct StaticAttachments {
    table: SerializerTable,
}

impl ContextAttachmentsApi for StaticAttachments {
    fn collect_attachments<'a>(
        &'a self,
        _payload: AttachmentCollectPayload,
    ) -> BoxFuture<'a, Result<Vec<AttachmentMessage>, SessionError>> {
        Box::pin(async { Ok(Vec::new()) })
    }

    fn static_attachments(
        &self,
        _context: &AttachmentContext,
    ) -> Result<Vec<AttachmentMessage>, SessionError> {
        Ok(vec![AttachmentMessage::new(
            "file",
            serde_json::json!("static"),
        )])
    }

    fn serialize_attachment(
        &self,
        _session_id: &SessionId,
        attachment: &AttachmentMessage,
    ) -> Result<AdapterMessage, SessionError> {
        self.table.serialize_attachment(attachment)
    }

    fn register_attachment_serialize_service(
        &self,
        subtype: &str,
        service: Box<dyn AttachmentSerializeService>,
    ) -> Result<(), SessionError> {
        self.table.register(subtype, service)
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
            api: Box::new(StaticAttachments {
                table: SerializerTable::with_text(&["file", CHANGED_FILES]),
            }),
        }))?;
        Ok(())
    }
}

/// 同时提供静态段与组装期收集的附件服务：静态段为 `static`，组装期收集为 `assembled`，
/// 并记录组装期看到的窗口上限；替身同时是这些附件的提供方，已为 `changed_files` 登记文本
/// 序列化服务。提供方自己控制只写一次：会话里已有它的附件时，组装期不再产出。
struct StaticAndAssembledAttachments {
    seen: Arc<Mutex<Option<(u64, u64, u64)>>>,
    table: SerializerTable,
}

impl StaticAndAssembledAttachments {
    fn file(text: &str) -> AttachmentMessage {
        AttachmentMessage::new(CHANGED_FILES, serde_json::json!(text))
    }

    fn already_written(messages: &[Message]) -> bool {
        messages.iter().any(
            |message| matches!(message, Message::Attachment(body) if body.subtype == CHANGED_FILES),
        )
    }
}

impl ContextAttachmentsApi for StaticAndAssembledAttachments {
    fn collect_attachments<'a>(
        &'a self,
        payload: AttachmentCollectPayload,
    ) -> BoxFuture<'a, Result<Vec<AttachmentMessage>, SessionError>> {
        Box::pin(async move {
            let AttachmentCollectPhase::ContextAssembly {
                context_window,
                max_input,
                max_output,
            } = payload.phase
            else {
                return Ok(Vec::new());
            };
            *self.seen.lock().unwrap() = Some((context_window, max_input, max_output));
            if Self::already_written(&payload.messages) {
                return Ok(Vec::new());
            }
            Ok(vec![Self::file("assembled")])
        })
    }

    fn static_attachments(
        &self,
        _context: &AttachmentContext,
    ) -> Result<Vec<AttachmentMessage>, SessionError> {
        Ok(vec![Self::file("static")])
    }

    fn serialize_attachment(
        &self,
        _session_id: &SessionId,
        attachment: &AttachmentMessage,
    ) -> Result<AdapterMessage, SessionError> {
        self.table.serialize_attachment(attachment)
    }

    fn register_attachment_serialize_service(
        &self,
        subtype: &str,
        service: Box<dyn AttachmentSerializeService>,
    ) -> Result<(), SessionError> {
        self.table.register(subtype, service)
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
                table: SerializerTable::with_text(&[CHANGED_FILES]),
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
        _parent_session_id: Option<&'a SessionId>,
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
        _reason: Option<SessionCloseReason>,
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

#[path = "codeagent_context/analyze.rs"]
mod analyze;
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
#[path = "codeagent_context/session_usage.rs"]
mod session_usage;
#[path = "codeagent_context/system_prompt.rs"]
mod system_prompt;
#[path = "codeagent_context/usage.rs"]
mod usage;
