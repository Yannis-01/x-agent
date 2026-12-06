#![allow(dead_code)]

pub use context_management_contracts::context::service::ContextService;
use context_management_contracts::{
    BoxFuture, SessionId,
    context::{
        ContextApi, ContextCommandArgs, ContextContext, ContextContextApi, ContextData,
        NormalizedTokenUsage, RequestContext, ViewError,
    },
    pending_deps::QuerySource,
    session::MessageRevision,
    session::service::SessionService,
};
pub use session_recorder::RecordingSessions;
use cordis_plugin_sdk::{FiberHandle, InjectSpec, PluginRunContext, Runtime, sdk::FunctionPlugin};
use core_contracts::{CallContext, ModelRouteScope};
use futures_util::StreamExt;
use model_access_contracts::{LlmRuntimeBinder, LlmRuntimeService, inference::*};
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

pub async fn model_context(model: impl LlmRuntimeApi + 'static) -> (Runtime, PluginRunContext) {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    publish_model(&runtime, model).await;
    let (plugin_ctx, _) =
        loop_context(&runtime, InjectSpec::none().require::<LlmRuntimeService>()).await;
    (runtime, plugin_ctx)
}

pub async fn publish_context(runtime: &Runtime, context: impl ContextApi + 'static) {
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

#[derive(Clone, Default)]
pub struct TestContext {
    events: Arc<Mutex<Vec<&'static str>>>,
    /// 快照里携带的工具清单；默认为空，需要验证工具过滤时由测试设置。
    pub tools: Vec<model_access_contracts::inference::ToolSchema>,
    /// 快照里携带的历史消息；默认为空，需要验证历史装配时由测试设置。
    pub history: Vec<AdapterMessage>,
}

impl TestContext {
    pub fn events(&self) -> Vec<&'static str> {
        self.events.lock().unwrap().clone()
    }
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
    ) -> BoxFuture<'a, Result<RequestContext, ViewError>> {
        Box::pin(async move {
            self.events.lock().unwrap().push("snapshot");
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
                messages: self.history.clone(),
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
                provider_id: "provider".into(),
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
