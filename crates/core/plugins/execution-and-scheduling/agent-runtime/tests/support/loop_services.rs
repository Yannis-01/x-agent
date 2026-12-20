#![allow(dead_code)]

use agent_runtime_contracts::services::execution_and_scheduling::events::LoopLifecycleWaterfall;
use agent_runtime_contracts::services::execution_and_scheduling::{
    LoopLifecycleHook, LoopLifecycleStage,
};
use context_management_contracts::session::MessageExt;
use context_management_contracts::{
    BoxFuture, QuerySource, SessionId,
    context::{
        ContextApi, ContextCommandArgs, ContextContext, ContextContextApi, ContextData,
        NormalizedTokenUsage, RequestContext, RequestContextOption, ViewError,
        context_attachments::{AttachmentCollectPayload, AttachmentCollectPhase},
        service::context_attachments::AttachmentCollectEvent,
    },
    session::{AttachmentMessage, Message, MessageBlock, MessageRevision},
};
pub use context_management_contracts::{
    context::service::ContextService, session::service::SessionService,
};
use cordis_plugin_sdk::{
    FiberHandle, InjectSpec, Listener, ListenerOptions, PluginRunContext, Runtime,
    sdk::FunctionPlugin,
};
use core_contracts::{CallContext, ModelRouteScope};
use futures_util::StreamExt;
use model_access_contracts::{LlmRuntimeBinder, LlmRuntimeService, inference::*};
pub use session_recorder::RecordingSessions;
use std::{
    convert::Infallible,
    num::NonZeroU32,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU32, Ordering},
    },
};
use tokio::sync::{Notify, mpsc};

#[path = "session_recorder.rs"]
mod session_recorder;

pub async fn publish_model(runtime: &Runtime, model: impl LlmRuntimeApi + 'static) {
    runtime
        .context()
        .plugin(
            FunctionPlugin::new(
                "test.model-provider",
                |ctx: PluginRunContext, service: Arc<LlmRuntimeService>| async move {
                    ctx.provide(service).unwrap();
                    Ok::<_, Infallible>(())
                },
            )
            .inject(InjectSpec::none()),
            LlmRuntimeService::new(ApiBinder(model)),
        )
        .await
        .unwrap();
}

/// 发布模型、上下文和会话服务的替身，返回声明了这三个依赖的 Loop 运行上下文。
///
/// 上下文服务与会话服务都是 Loop 的必需依赖；这里的上下文替身按会话已写入的消息装配请求。
pub async fn model_context(model: impl LlmRuntimeApi + 'static) -> (Runtime, PluginRunContext) {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    publish_model(&runtime, model).await;
    publish_session_backed_context(&runtime).await;
    let (plugin_ctx, _) = loop_context(
        &runtime,
        InjectSpec::none()
            .require::<LlmRuntimeService>()
            .require::<ContextService>()
            .require::<SessionService>(),
    )
    .await;
    (runtime, plugin_ctx)
}

/// 发布会话服务替身，并发布按它已写入的消息装配请求上下文的上下文替身。
pub async fn publish_session_backed_context(runtime: &Runtime) -> (TestContext, RecordingSessions) {
    let sessions = publish_sessions(runtime).await;
    let context = publish_session_context(runtime, &sessions).await;
    (context, sessions)
}

/// 发布一个按给定会话替身已写入的消息装配请求上下文的上下文替身。
pub async fn publish_session_context(
    runtime: &Runtime,
    sessions: &RecordingSessions,
) -> TestContext {
    let context = TestContext::default();
    context.attach_sessions(sessions);
    publish_context(runtime, context.clone()).await;
    context
}

/// 发布宿主判定的启动方式；必须在创建 Runtime 之前调用，实例创建时读取它。
pub async fn publish_launch(runtime: &Runtime, mode: core_runtime_services::LaunchMode) {
    runtime
        .context()
        .plugin(
            FunctionPlugin::new(
                "test.launch-context",
                |ctx: PluginRunContext, mode: Arc<core_runtime_services::LaunchMode>| async move {
                    ctx.provide(Arc::new(
                        core_runtime_services::LaunchContextService::for_mode(*mode),
                    ))
                    .unwrap();
                    Ok::<_, Infallible>(())
                },
            )
            .inject(InjectSpec::none()),
            mode,
        )
        .await
        .unwrap();
}
pub async fn publish_context(runtime: &Runtime, context: impl ContextApi + 'static) {
    runtime
        .context()
        .plugin(codeagent_plugin_session_state::SessionStatePlugin, ())
        .await
        .unwrap();
    runtime
        .context()
        .plugin(
            FunctionPlugin::new(
                "test.context-provider",
                |ctx: PluginRunContext, service: Arc<ContextService>| async move {
                    ctx.provide(service).unwrap();
                    Ok::<_, Infallible>(())
                },
            )
            .inject(InjectSpec::none()),
            ContextService {
                api: Box::new(context),
            },
        )
        .await
        .unwrap();
}

/// 发布会话服务替身；返回的句柄用于读取 Loop 写入的消息，或让之后的写入失败。
pub async fn publish_sessions(runtime: &Runtime) -> RecordingSessions {
    let sessions = RecordingSessions::default();
    runtime
        .context()
        .plugin(
            FunctionPlugin::new(
                "test.session-provider",
                |ctx: PluginRunContext, service: Arc<SessionService>| async move {
                    ctx.provide(service).unwrap();
                    Ok::<_, Infallible>(())
                },
            )
            .inject(InjectSpec::none()),
            session_recorder::session_service(sessions.clone()),
        )
        .await
        .unwrap();
    sessions
}

pub async fn loop_context(
    runtime: &Runtime,
    inject: InjectSpec,
) -> (PluginRunContext, FiberHandle) {
    let (send, receive) = tokio::sync::oneshot::channel();
    let send = Mutex::new(Some(send));
    let fiber = runtime
        .context()
        .plugin(
            FunctionPlugin::new(
                "test.loop-consumer",
                move |ctx: PluginRunContext, _: Arc<()>| {
                    send.lock().unwrap().take().unwrap().send(ctx).ok().unwrap();
                    async { Ok::<_, Infallible>(()) }
                },
            )
            .inject(inject),
            (),
        )
        .await
        .unwrap();
    (receive.await.unwrap(), fiber)
}

/// 对齐生产环境，轮次开始的 waterfall 返回前完成附件收集和写入。
pub async fn publish_turn_attachment_collection(runtime: &Runtime) {
    runtime
        .context()
        .plugin(
            FunctionPlugin::new(
                "test.turn-attachment-collector",
                |ctx: PluginRunContext, _: Arc<()>| async move {
                    let listener_ctx = ctx.clone();
                    let listener =
                        Listener::<LoopLifecycleWaterfall>::around(move |_, hook, next| {
                            let listener_ctx = listener_ctx.clone();
                            Box::pin(async move {
                                if hook.stage == LoopLifecycleStage::BeforeTurnStart {
                                    collect_and_persist(&listener_ctx, &hook).await?;
                                }
                                next.run(hook).await
                            })
                        })
                        .options(ListenerOptions::global());
                    ctx.on(listener).unwrap();
                    Ok::<_, Infallible>(())
                },
            )
            .inject(InjectSpec::none().require::<SessionService>()),
            (),
        )
        .await
        .unwrap();
}

/// 发布一轮附件收集，并把收集到的字符串附件写成会话里的附件消息。
async fn collect_and_persist(
    ctx: &PluginRunContext,
    payload: &LoopLifecycleHook,
) -> Result<(), cordis_plugin_sdk::CallbackError> {
    let collected = AttachmentCollectPayload {
        session_id: payload.session_id.clone(),
        query_source: context_management_contracts::QuerySource("main".into()),
        model: core_contracts::ModelRef {
            provider_id: Some("test".into()),
            model_id: "test-model".into(),
        },
        messages: Vec::new(),
        cancellation: core_contracts::CancellationToken::new(),
        phase: AttachmentCollectPhase::TurnStart {
            turn_id: payload.turn_id.clone().unwrap_or_default(),
        },
        attachments: Vec::new(),
    };
    let session_id = collected.session_id.clone();
    let attachments = ctx
        .waterfall::<AttachmentCollectEvent, _, _>(collected, |collected| async move {
            Ok::<_, cordis_plugin_sdk::CallbackError>(collected.attachments)
        })
        .await
        .map_err(cordis_plugin_sdk::CallbackError::with_source)?;
    if attachments.is_empty() {
        return Ok(());
    }
    let Ok(sessions) = ctx.get::<SessionService>() else {
        return Ok(());
    };
    for attachment in attachments {
        let message = attachment_message(&attachment);
        let session_id = session_id.clone();
        let result = sessions
            .call_async(|sessions, _| async move {
                sessions
                    .api
                    .append_message(&session_id, message, None)
                    .await
            })
            .await;
        if !matches!(result, Ok(Ok(_))) {
            break;
        }
    }
    Ok(())
}

/// 收集到的附件本身就是附件消息：提供方类型、元数据和界面片段类型在消息里，`is_mute` 在
/// 消息头，原样写入会话，与生产把收集到的附件写入会话的形态一致。
fn attachment_message(attachment: &AttachmentMessage) -> Message {
    Message::Attachment(attachment.clone())
}

#[derive(Clone, Default)]
pub struct TestContext {
    events: Arc<Mutex<Vec<&'static str>>>,
    /// 快照里携带的工具清单；默认为空，需要验证工具过滤时由测试设置。
    pub tools: Vec<model_access_contracts::inference::ToolSchema>,
    /// 快照里携带的历史消息；默认为空，需要验证历史装配时由测试设置。
    /// 挂了会话替身时，历史消息排在本会话已写入的消息之前。
    pub history: Vec<AdapterMessage>,
    /// 挂上会话替身时，请求上下文按会话已写入的消息装配（与生产装配一致）。
    sessions: Arc<Mutex<Option<RecordingSessions>>>,
}

impl TestContext {
    pub fn events(&self) -> Vec<&'static str> {
        self.events.lock().unwrap().clone()
    }

    /// 让请求上下文反映会话写入；必须在发布上下文服务之后、运行 Loop 之前调用。
    pub fn attach_sessions(&self, sessions: &RecordingSessions) {
        *self.sessions.lock().unwrap() = Some(sessions.clone());
    }

    /// 本次请求上下文的消息：挂了会话替身时为「固定历史 + 会话已写入的消息」，否则只有固定历史。
    fn request_messages(&self) -> Vec<AdapterMessage> {
        match self.sessions.lock().unwrap().clone() {
            Some(sessions) => self
                .history
                .iter()
                .cloned()
                .chain(adapter_messages(sessions.appended()))
                .collect(),
            None => self.history.clone(),
        }
    }
}

/// 把会话消息转换成模型适配器格式；与上下文插件的请求装配保持一致。
fn adapter_messages(messages: Vec<Message>) -> Vec<AdapterMessage> {
    messages
        .into_iter()
        .filter_map(|message| {
            let role = match &message {
                Message::Assistant(_) => Role::Assistant,
                // 边界不是对话内容，不进入模型请求。
                Message::CompactBoundary(_) | Message::RevertBoundary(_) => return None,
                // 附件与扩展：只有登记了序列化服务的提供方类型才发给模型。这些用例里运行时只为
                // `steer` 登记（正文作为一条用户侧文本），其他附件不发给模型。
                Message::Attachment(body) | Message::Extension(body) => {
                    if body.subtype != "steer" {
                        return None;
                    }
                    let text = body.content.as_str()?.to_owned();
                    return Some(AdapterMessage {
                        role: Role::User,
                        content: MessageContent::Text(text),
                    });
                }
                Message::System(_) | Message::User(_) | Message::Tool(_) => Role::User,
            };
            let blocks: Vec<ContentBlock> = message
                .blocks()
                .iter()
                .cloned()
                .filter_map(|block| match block {
                    MessageBlock::Text { text } => Some(ContentBlock::Text {
                        text,
                        citations: None,
                        cache_control: None,
                    }),
                    MessageBlock::Thinking { thinking } => Some(ContentBlock::Thinking {
                        thinking,
                        signature: None,
                    }),
                    MessageBlock::ToolUse { id, name, input } => Some(ContentBlock::ToolUse {
                        id: id.as_str().to_owned(),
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
                        tool_use_id: tool_use_id.as_str().to_owned(),
                        content: Some(MessageContent::Text(match content {
                            serde_json::Value::String(text) => text,
                            other => other.to_string(),
                        })),
                        is_error: Some(is_error),
                        cache_control: None,
                    }),
                    _ => None,
                })
                .collect();
            match blocks.as_slice() {
                [] => None,
                [ContentBlock::Text { text, .. }] => Some(AdapterMessage {
                    role,
                    content: MessageContent::Text(text.clone()),
                }),
                _ => Some(AdapterMessage {
                    role,
                    content: MessageContent::Blocks(blocks),
                }),
            }
        })
        .collect()
}

impl ContextApi for TestContext {
    fn get_session_context<'a>(
        &'a self,
        _: &'a SessionId,
    ) -> BoxFuture<'a, Result<Option<ContextContext>, ViewError>> {
        Box::pin(async move {
            let mut events = self.events.lock().unwrap();
            let context = events
                .contains(&"create")
                .then(|| Arc::new(self.clone()) as ContextContext);
            events.push("get");
            Ok(context)
        })
    }

    fn create_session_context<'a>(
        &'a self,
        _: &'a SessionId,
    ) -> BoxFuture<'a, Result<ContextContext, ViewError>> {
        Box::pin(async move {
            self.events.lock().unwrap().push("create");
            Ok(Arc::new(self.clone()) as ContextContext)
        })
    }

    fn delete_session_context<'a>(
        &'a self,
        _: &'a SessionId,
    ) -> BoxFuture<'a, Result<(), ViewError>> {
        unreachable!()
    }
}

impl ContextContextApi for TestContext {
    fn get_request_context<'a>(
        &'a self,
        session_id: &'a SessionId,
        _: Option<MessageRevision>,
        model: ModelRef,
        query_source: QuerySource,
        _: Option<RequestContextOption>,
    ) -> BoxFuture<'a, Result<RequestContext, ViewError>> {
        Box::pin(async move {
            self.events.lock().unwrap().push("snapshot");
            let messages = self.request_messages();
            Ok(RequestContext {
                session_id: session_id.clone(),
                revision: MessageRevision {
                    revision_id: "current".into(),
                },
                model,
                query_source,
                system: vec![SystemBlock {
                    text: "system from context".into(),
                    cache_control: None,
                }],
                messages,
                tools: self.tools.clone(),
            })
        })
    }

    fn get_usage<'a>(
        &'a self,
        _: &'a SessionId,
        _: Option<MessageRevision>,
    ) -> BoxFuture<'a, Result<Option<NormalizedTokenUsage>, ViewError>> {
        unreachable!()
    }

    fn analyze_context<'a>(
        &'a self,
        _: &'a SessionId,
        _: Option<MessageRevision>,
        _: ModelRef,
    ) -> BoxFuture<'a, Result<ContextData, ViewError>> {
        unreachable!()
    }

    fn run_context_command<'a>(
        &'a self,
        _: &'a SessionId,
        _: ContextCommandArgs,
        _: ModelRef,
    ) -> BoxFuture<'a, Result<ContextData, ViewError>> {
        unreachable!()
    }

    fn set_system_prompt<'a>(
        &'a self,
        _: &'a SessionId,
        _: Option<String>,
    ) -> BoxFuture<'a, Result<(), ViewError>> {
        unreachable!()
    }

    fn append_system_prompt<'a>(
        &'a self,
        _: &'a SessionId,
        _: Option<String>,
    ) -> BoxFuture<'a, Result<(), ViewError>> {
        unreachable!()
    }
}

/// 可在获取会话时停住的上下文替身，用于检验准备过程中的释放与关停。
///
/// 第 `block_at` 次获取会话时（从 1 开始计数）先发出 `started`，然后停住，
/// 直到调用 [`Self::release`]；0 表示从不停住。
#[derive(Clone)]
pub struct BlockingContext {
    block_at: u32,
    gets: Arc<AtomicU32>,
    started: mpsc::UnboundedSender<()>,
    resumed: Arc<Notify>,
}

impl BlockingContext {
    /// 创建替身；返回的接收端在替身停住时收到通知。
    pub fn new(block_at: u32) -> (Self, mpsc::UnboundedReceiver<()>) {
        let (started, started_rx) = mpsc::unbounded_channel();
        (
            Self {
                block_at,
                gets: Arc::default(),
                started,
                resumed: Arc::default(),
            },
            started_rx,
        )
    }

    /// 放行停住的获取请求；没有停住的请求时没有效果。
    pub fn release(&self) {
        self.resumed.notify_one();
    }
}

impl ContextApi for BlockingContext {
    fn get_session_context<'a>(
        &'a self,
        _: &'a SessionId,
    ) -> BoxFuture<'a, Result<Option<ContextContext>, ViewError>> {
        Box::pin(async move {
            let nth = self.gets.fetch_add(1, Ordering::SeqCst) + 1;
            if nth == self.block_at {
                let _ = self.started.send(());
                self.resumed.notified().await;
            }
            Ok(None)
        })
    }

    fn create_session_context<'a>(
        &'a self,
        _: &'a SessionId,
    ) -> BoxFuture<'a, Result<ContextContext, ViewError>> {
        Box::pin(async move { Ok(Arc::new(self.clone()) as ContextContext) })
    }

    fn delete_session_context<'a>(
        &'a self,
        _: &'a SessionId,
    ) -> BoxFuture<'a, Result<(), ViewError>> {
        unreachable!("the runtime never deletes a session context")
    }
}

impl ContextContextApi for BlockingContext {
    fn get_request_context<'a>(
        &'a self,
        _: &'a SessionId,
        _: Option<MessageRevision>,
        _: ModelRef,
        _: QuerySource,
        _: Option<RequestContextOption>,
    ) -> BoxFuture<'a, Result<RequestContext, ViewError>> {
        unreachable!("the runtime never assembles a request context")
    }

    fn get_usage<'a>(
        &'a self,
        _: &'a SessionId,
        _: Option<MessageRevision>,
    ) -> BoxFuture<'a, Result<Option<NormalizedTokenUsage>, ViewError>> {
        unreachable!()
    }

    fn analyze_context<'a>(
        &'a self,
        _: &'a SessionId,
        _: Option<MessageRevision>,
        _: ModelRef,
    ) -> BoxFuture<'a, Result<ContextData, ViewError>> {
        unreachable!()
    }

    fn run_context_command<'a>(
        &'a self,
        _: &'a SessionId,
        _: ContextCommandArgs,
        _: ModelRef,
    ) -> BoxFuture<'a, Result<ContextData, ViewError>> {
        unreachable!()
    }

    fn set_system_prompt<'a>(
        &'a self,
        _: &'a SessionId,
        _: Option<String>,
    ) -> BoxFuture<'a, Result<(), ViewError>> {
        unreachable!()
    }

    fn append_system_prompt<'a>(
        &'a self,
        _: &'a SessionId,
        _: Option<String>,
    ) -> BoxFuture<'a, Result<(), ViewError>> {
        unreachable!()
    }
}

pub struct TestModel<F>(pub F);

impl<F> LlmRuntimeApi for TestModel<F>
where
    F: Fn(Option<PrepareCallOptions>) -> Result<PreparedCall, CoreError> + Send + Sync,
{
    fn prepare_call(
        &self,
        options: Option<PrepareCallOptions>,
        _: Option<CancellationToken>,
    ) -> RuntimeFuture<'_, PreparedCall> {
        Box::pin(async move { (self.0)(options) })
    }

    fn model_context_window(
        &self,
        _: Option<ModelTargetOptions>,
    ) -> RuntimeFuture<'_, ModelContextWindow> {
        unreachable!()
    }

    fn register_codec(
        &self,
        _: ProtocolProfile,
        _: Arc<dyn ProtocolCodec>,
    ) -> Result<CodecHandle, CoreError> {
        unreachable!()
    }
}

/// 把只实现推理 API 的测试替身适配成 Cordis 服务需要的绑定器。
struct ApiBinder<A>(A);

impl<A> LlmRuntimeBinder for ApiBinder<A>
where
    A: LlmRuntimeApi + 'static,
{
    fn bind<'a>(
        &'a self,
        _: CallContext,
        _: Option<&'a ModelRouteScope>,
    ) -> Result<Box<dyn LlmRuntimeApi + 'a>, CoreError> {
        Ok(Box::new(Borrowed(&self.0)))
    }
}

/// 借用式推理 API：绑定句柄只在本次调用内存活，不需要克隆测试替身。
struct Borrowed<'a, A: ?Sized>(&'a A);

impl<A> LlmRuntimeApi for Borrowed<'_, A>
where
    A: LlmRuntimeApi + ?Sized,
{
    fn prepare_call(
        &self,
        options: Option<PrepareCallOptions>,
        signal: Option<CancellationToken>,
    ) -> RuntimeFuture<'_, PreparedCall> {
        self.0.prepare_call(options, signal)
    }

    fn model_context_window(
        &self,
        target: Option<ModelTargetOptions>,
    ) -> RuntimeFuture<'_, ModelContextWindow> {
        self.0.model_context_window(target)
    }

    fn register_codec(
        &self,
        profile: ProtocolProfile,
        codec: Arc<dyn ProtocolCodec>,
    ) -> Result<CodecHandle, CoreError> {
        self.0.register_codec(profile, codec)
    }
}

/// 一次性分发的测试后端：`stream` 取走闭包，`complete` 在本套件里不使用。
struct FixtureDispatch<F>(Mutex<Option<F>>);

impl<F> PreparedCallBackend for FixtureDispatch<F>
where
    F: FnOnce(AdapterCall) -> ChunkStream + Send + 'static,
{
    fn stream(&self, input: AdapterCall) -> ChunkStream {
        let dispatch = self.0.lock().unwrap().take().expect("one dispatch");
        dispatch(input)
    }

    fn complete(&self, _: AdapterCall) -> PreparedCompletion<'_> {
        panic!("the agent loop must read the stream")
    }
}

pub fn prepared(
    dispatch: impl FnOnce(AdapterCall) -> ChunkStream + Send + 'static,
) -> PreparedCall {
    PreparedCall::new(
        ModelInfo {
            model: ModelRef {
                provider_id: Some("provider".into()),
                model_id: "model".into(),
            },
            capabilities: Default::default(),
        },
        RetryHint {
            max_attempts: NonZeroU32::MIN,
        },
        None,
        FixtureDispatch(Mutex::new(Some(dispatch))),
    )
}

pub fn tool_block(id: &str, text: &str) -> ContentBlock {
    let operation = core_contracts::TextOperation::SaveArtifact;
    ContentBlock::ToolUse {
        id: id.into(),
        name: tool_execution_contracts::services::text_tool_name(operation).into(),
        input: serde_json::json!({ "text": text }),
        caller: None,
        cache_control: None,
    }
}

pub fn reply(content: Vec<ContentBlock>, input_tokens: u64) -> Chunk {
    Chunk::Finish(Ok(ModelReply {
        message_id: None,
        content,
        finish: StopReason::EndTurn,
        usage: ModelUsage {
            input_tokens,
            ..Default::default()
        },
    }))
}

/// 纯文本的最终答复，不包含工具调用。
pub fn final_answer() -> Chunk {
    reply(
        vec![ContentBlock::Text {
            text: "done".into(),
            citations: None,
            cache_control: None,
        }],
        1,
    )
}

/// 发出包含一个已完成工具调用块的模型流。
pub fn tool_call_answer() -> Vec<Chunk> {
    vec![
        Chunk::BlockCompleted {
            block_index: 0,
            block: tool_block("a", "first"),
        },
        reply(vec![tool_block("a", "first")], 1),
    ]
}

/// 第 1 次请求返回一个工具调用，之后的请求直接给出最终答复。
pub fn tool_then_final_model() -> impl LlmRuntimeApi {
    let first = Arc::new(std::sync::atomic::AtomicBool::new(true));
    TestModel(move |_| {
        let first = first.clone();
        Ok(prepared(move |_| {
            let chunks = if first.swap(false, std::sync::atomic::Ordering::SeqCst) {
                tool_call_answer()
            } else {
                vec![final_answer()]
            };
            futures_util::stream::iter(chunks).boxed()
        }))
    })
}

/// 每一次请求都返回同一个工具调用，直到预算让运行停止。
pub fn always_tool_model() -> impl LlmRuntimeApi {
    TestModel(|_| {
        Ok(prepared(|_| {
            futures_util::stream::iter(tool_call_answer()).boxed()
        }))
    })
}

/// 每一次请求都给出不带工具调用的最终答复。
pub fn final_answer_model() -> impl LlmRuntimeApi {
    TestModel(|_| {
        Ok(prepared(|_| {
            futures_util::stream::iter([final_answer()]).boxed()
        }))
    })
}
