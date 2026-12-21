//! 端到端测试的基座：把真实的 Runtime 插件和 execution-plans 插件挂在同一个 Cordis 运行时上。
//!
//! 端到端测试验证的是各个模块接在一起之后的行为，所以 Runtime 那一侧用真实的
//! `AgentRuntimePlugin`（真实的 Loop、真实的续推询问、真实的取消令牌），goal 那一侧用真实的
//! [`ExecutionPlansPlugin`] 装配。宿主提供的服务是替身：
//!
//! - [`TestContext`]：上下文服务。Runtime 向它取得会话的上下文句柄，再由句柄组装模型请求。
//!   请求的消息取自会话替身里已经写入的消息。
//! - [`ScriptedModel`]：模型服务。它按脚本回答：一次请求要么发出一个 `update_goal` 的工具调用，
//!   要么返回纯文本。
//! - [`FakeSession`]（`session.rs`）：会话服务。Runtime 向它写入消息，goal 的续推监听器从它读取
//!   这次 Run 的消息来构造证据。
//! - [`FakeSessionMeta`]（`fakes.rs`）：会话元数据服务，目标保存在这里。
//! - [`FakeToolRuntime`]（`tool_runtime.rs`）：工具运行时。两个目标工具注册在它上面，模型发出的
//!   `update_goal` 调用经它到达工具。
//!
//! 评估器不经过模型：基座把 [`FakeEvaluator`]（`evaluator.rs`）经插件配置注入，测试用它的脚本控制
//! 评估的结论和时机。
//!
//! 用法：`EndToEndHost::start(model, evaluator).await`，然后 `host.goal_service()` 取得业务接口。

use std::convert::Infallible;
use std::io;
use std::num::NonZeroU32;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use agent_runtime_contracts::execution_and_scheduling::VisibilityStatus;
use agent_runtime_contracts::services::execution_and_scheduling::AgentRuntimeService;
use codeagent_plugin_agent_runtime::AgentRuntimePlugin;
use codeagent_plugin_execution_plans::ExecutionPlansConfig;
use codeagent_plugin_execution_plans::goal::service::{GoalService, GoalServiceHandle};
use codeagent_plugin_execution_plans::goal::tools::UPDATE_GOAL_TOOL;
use codeagent_plugin_execution_plans::plugin::Activation;
use codeagent_plugin_execution_plans::{ExecutionPlansPlugin, Factory};
use context_management_contracts::QuerySource;
use context_management_contracts::context::service::ContextService;
use context_management_contracts::context::{
    ContextApi, ContextCommandArgs, ContextContext, ContextContextApi, ContextData,
    NormalizedTokenUsage, RequestContext, RequestContextOption, ViewError,
};
use context_management_contracts::session::session::MessageRevision;
use context_management_contracts::{BoxFuture, SessionId};
use cordis_plugin_sdk::{InjectSpec, Plugin, PluginRunContext, Runtime, Service};
use core_contracts::{CancellationToken, ModelRef};
use futures_util::{StreamExt, stream};
use model_access_contracts::inference::{
    AdapterCall, AdapterMessage, Chunk, ChunkStream, CoreError, LlmRuntimeApi, MessageContent,
    ModelCapabilities, ModelContextWindow, ModelInfo, ModelReply, ModelTargetOptions, ModelUsage,
    PrepareCallOptions, PreparedCall, ProtocolCodec, ProtocolProfile, Role, StopReason,
    SystemBlock,
};
use serde_json::json;
use tool_execution_contracts::ToolAuthority;

use super::{
    FakeEvaluator, FakeSession, FakeSessionMeta, FakeToolRuntime, meta_service,
    tool_runtime_service,
};

/// 会话消息里标记输入来源的键，与 Runtime 写入插件生成的输入时使用的键相同。
const INPUT_ORIGIN_META_KEY: &str = "inputOrigin";
/// `inputOrigin` 的这个取值表示这条输入由插件生成。
const INPUT_ORIGIN_SYSTEM: &str = "system";
/// 模型回复里 `update_goal` 调用的标识。每次 Run 里最多声明一次完成，各次回复可以共用它。
const UPDATE_GOAL_CALL_ID: &str = "call-update-goal";

/// 轮询运行时状态的上限。
const WAIT_TIMEOUT: Duration = Duration::from_secs(30);
/// 轮询运行时状态的间隔。
const WAIT_POLL: Duration = Duration::from_millis(5);

// ---------------------------------------------------------------------------
// 上下文服务
// ---------------------------------------------------------------------------

/// 上下文服务的替身。
///
/// Runtime 向它取得会话的上下文句柄，再由句柄组装模型请求。请求的系统提示是一段固定文字，消息是
/// 会话服务里这个会话已经写入的消息，工具名单为空：模型要不要调用工具由 [`ScriptedModel`] 的脚本
/// 决定，不依赖请求里的工具名单。
///
/// 它与 [`FakeSession`] 共用同一份消息：Runtime 写入会话的每一条消息，下一次模型请求都能读到。
#[derive(Clone, Default)]
pub struct TestContext {
    /// 已经创建过上下文句柄的会话。
    created: Arc<Mutex<Vec<SessionId>>>,
    /// 会话消息的来源。
    sessions: Option<FakeSession>,
}

impl TestContext {
    /// 让替身从这份会话替身读取消息。
    pub fn reading(self, sessions: FakeSession) -> Self {
        Self {
            sessions: Some(sessions),
            ..self
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Vec<SessionId>> {
        self.created
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

impl ContextApi for TestContext {
    /// 读取会话的上下文句柄：会话创建过之后才有。
    fn get_session_context<'a>(
        &'a self,
        session_id: &'a SessionId,
    ) -> BoxFuture<'a, Result<Option<ContextContext>, ViewError>> {
        Box::pin(async move {
            let created = self.lock().contains(session_id);
            Ok(created.then(|| Arc::new(self.clone()) as ContextContext))
        })
    }

    /// 创建会话的上下文句柄。重复创建返回“已存在”。
    fn create_session_context<'a>(
        &'a self,
        session_id: &'a SessionId,
    ) -> BoxFuture<'a, Result<ContextContext, ViewError>> {
        Box::pin(async move {
            let mut created = self.lock();
            if created.contains(session_id) {
                return Err(ViewError::SessionAlreadyExists);
            }
            created.push(session_id.clone());
            Ok(Arc::new(self.clone()) as ContextContext)
        })
    }

    /// Runtime 不删除会话的上下文。
    fn delete_session_context<'a>(
        &'a self,
        _session_id: &'a SessionId,
    ) -> BoxFuture<'a, Result<(), ViewError>> {
        unreachable!("the agent runtime never deletes a session context")
    }
}

impl ContextContextApi for TestContext {
    /// 端到端宿主不使用会话级系统提示词替换。
    fn set_system_prompt<'a>(
        &'a self,
        _session_id: &'a SessionId,
        _system_prompt: Option<String>,
    ) -> BoxFuture<'a, Result<(), ViewError>> {
        unreachable!("the end-to-end host never replaces the session system prompt")
    }

    /// 端到端宿主不使用会话级系统提示词追加段。
    fn append_system_prompt<'a>(
        &'a self,
        _session_id: &'a SessionId,
        _append_system_prompt: Option<String>,
    ) -> BoxFuture<'a, Result<(), ViewError>> {
        unreachable!("the end-to-end host never appends to the session system prompt")
    }

    /// 组装一次模型请求：消息取自会话服务里这个会话已经写入的消息。
    fn get_request_context<'a>(
        &'a self,
        session_id: &'a SessionId,
        _revision: Option<MessageRevision>,
        model: ModelRef,
        query_source: QuerySource,
        _option: Option<RequestContextOption>,
    ) -> BoxFuture<'a, Result<RequestContext, ViewError>> {
        Box::pin(async move {
            let sessions = self
                .sessions
                .clone()
                .expect("the fake context reads a session fake");
            let messages = request_messages(&sessions.messages_of(session_id));
            Ok(RequestContext {
                session_id: session_id.clone(),
                revision: MessageRevision {
                    revision_id: String::from("current"),
                },
                model,
                query_source,
                system: vec![SystemBlock {
                    text: String::from("system from the end-to-end host"),
                    cache_control: None,
                }],
                messages,
                tools: Vec::new(),
            })
        })
    }

    fn get_usage<'a>(
        &'a self,
        _session_id: &'a SessionId,
        _revision: Option<MessageRevision>,
    ) -> BoxFuture<'a, Result<Option<NormalizedTokenUsage>, ViewError>> {
        unreachable!("the agent loop never reads the recorded usage")
    }

    fn analyze_context<'a>(
        &'a self,
        _session_id: &'a SessionId,
        _revision: Option<MessageRevision>,
        _model: ModelRef,
    ) -> BoxFuture<'a, Result<ContextData, ViewError>> {
        unreachable!("the agent loop never analyzes the context")
    }

    fn run_context_command<'a>(
        &'a self,
        _session_id: &'a SessionId,
        _args: ContextCommandArgs,
        _model: ModelRef,
    ) -> BoxFuture<'a, Result<ContextData, ViewError>> {
        unreachable!("the agent loop never runs a context command")
    }
}

/// 把会话消息转换成模型适配器的格式；与上下文插件的请求装配保持一致。
///
/// 只取文本：助手的文本按助手角色发送，其余按用户角色发送。工具调用和工具结果在会话里各是一
/// 条消息，转换后模型看到的是它们的文字，这已经足够让模型脚本按请求次数回答。
fn request_messages(
    messages: &[context_management_contracts::session::Message],
) -> Vec<AdapterMessage> {
    messages
        .iter()
        .filter_map(|message| {
            let role = match message {
                context_management_contracts::session::Message::Assistant(_) => Role::Assistant,
                _ => Role::User,
            };
            let text = context_management_contracts::session::MessageExt::blocks(message)
                .iter()
                .filter_map(|block| match block {
                    context_management_contracts::session::MessageBlock::Text { text } => {
                        Some(text.clone())
                    }
                    _ => None,
                })
                .collect::<Vec<_>>()
                .join("\n");
            (!text.is_empty()).then(|| AdapterMessage {
                role,
                content: MessageContent::Text(text),
            })
        })
        .collect()
}

// ---------------------------------------------------------------------------
// 模型服务
// ---------------------------------------------------------------------------

/// 一次模型请求的回答。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reply {
    /// 发出一个 `update_goal(status = complete)` 的工具调用。
    DeclareComplete,
    /// 返回一段纯文本，不调用工具。
    Text,
}

/// 按脚本回答的模型：实现 [`LlmRuntimeApi`]。
///
/// 脚本是“每一次运行里，模型声明一次完成”：每次 Run 的第一次请求发出一个
/// `update_goal(status = complete)` 的工具调用，这次 Run 之后的请求都返回纯文本。所以一次 Run 固定
/// 是两轮——声明完成，然后回复纯文本——每个测试都能自己结束：续推没有按预期停下时，测试得到的
/// 是断言失败，而不是一直等待。
///
/// 模型替身靠会话里的消息认出“新的一次运行”：Loop 在每次 Run 开始时写入一条角色为用户的输入
/// 消息，之后这次 Run 的模型回复都是助手或工具的消息。所以每次请求时，会话里最后一条消息的
/// 角色是用户，就说明这是这次 Run 的第一次请求。
#[derive(Clone, Default)]
pub struct ScriptedModel {
    /// 共享状态；克隆只复制这个 `Arc`。
    state: Arc<ModelState>,
}

/// 模型替身的共享状态。
#[derive(Default)]
struct ModelState {
    /// 收到的请求数。
    requests: AtomicUsize,
    /// 会话消息的来源：模型靠它认出一次新的运行。
    sessions: Option<FakeSession>,
}

impl ScriptedModel {
    /// 构造一个模型，它从这份会话替身读取消息来认出一次新的运行。
    pub fn reading(self, sessions: FakeSession) -> Self {
        Self {
            state: Arc::new(ModelState {
                requests: AtomicUsize::new(0),
                sessions: Some(sessions),
            }),
        }
    }

    /// 收到的请求数。
    pub fn requests(&self) -> usize {
        self.state.requests.load(Ordering::SeqCst)
    }

    /// 这次请求是不是当前这次 Run 的第一次请求。
    fn first_request_of_run(&self) -> bool {
        self.state
            .sessions
            .as_ref()
            .expect("the fake model reads a session fake")
            .messages_of(&"s".into())
            .last()
            .is_none_or(|message| {
                matches!(
                    message,
                    context_management_contracts::session::Message::User(_)
                )
            })
    }
}

impl LlmRuntimeApi for ScriptedModel {
    /// 准备一次调用：这次 Run 的第一次请求发出工具调用，其余请求返回纯文本。
    fn prepare_call(
        &self,
        _options: Option<PrepareCallOptions>,
        _signal: Option<CancellationToken>,
    ) -> model_access_contracts::inference::RuntimeFuture<'_, PreparedCall> {
        Box::pin(async move {
            self.state.requests.fetch_add(1, Ordering::SeqCst);
            let reply = if self.first_request_of_run() {
                Reply::DeclareComplete
            } else {
                Reply::Text
            };
            Ok(prepared(move |_| match reply {
                Reply::DeclareComplete => {
                    let block = update_goal_block();
                    stream::iter([
                        Chunk::BlockCompleted {
                            block_index: 0,
                            block: block.clone(),
                        },
                        reply_chunk(vec![block]),
                    ])
                    .boxed()
                }
                Reply::Text => stream::iter([reply_chunk(vec![text_block()])]).boxed(),
            }))
        })
    }

    /// Loop 不查询上下文窗口。
    fn model_context_window(
        &self,
        _target: Option<ModelTargetOptions>,
    ) -> model_access_contracts::inference::RuntimeFuture<'_, ModelContextWindow> {
        unreachable!("the agent loop never queries the context window")
    }

    /// Loop 不登记协议编解码器。
    fn register_codec(
        &self,
        _profile: ProtocolProfile,
        _codec: Arc<dyn ProtocolCodec>,
    ) -> Result<model_access_contracts::inference::CodecHandle, CoreError> {
        unreachable!("the agent loop never registers a codec")
    }
}

/// 一个发出 `update_goal(status = complete)` 调用的内容块。
fn update_goal_block() -> model_access_contracts::inference::ContentBlock {
    model_access_contracts::inference::ContentBlock::ToolUse {
        id: UPDATE_GOAL_CALL_ID.to_owned(),
        name: String::from(UPDATE_GOAL_TOOL),
        input: json!({"status": "complete"}),
        caller: None,
        cache_control: None,
    }
}

/// 一个纯文本内容块。
fn text_block() -> model_access_contracts::inference::ContentBlock {
    model_access_contracts::inference::ContentBlock::Text {
        text: String::from("done"),
        citations: None,
        cache_control: None,
    }
}

/// 一次模型回复的终态：内容是 `content`，输入 3 个 token。
fn reply_chunk(content: Vec<model_access_contracts::inference::ContentBlock>) -> Chunk {
    Chunk::Finish(Ok(ModelReply {
        message_id: None,
        content,
        finish: StopReason::EndTurn,
        usage: ModelUsage {
            input_tokens: 3,
            ..Default::default()
        },
    }))
}

/// 把只实现推理接口的模型替身适配成 Cordis 服务需要的绑定器。
struct ApiBinder(Arc<ScriptedModel>);

impl model_access_contracts::LlmRuntimeBinder for ApiBinder {
    fn bind<'a>(
        &'a self,
        _context: core_contracts::CallContext,
        _routes: Option<&'a core_contracts::ModelRouteScope>,
    ) -> Result<Box<dyn LlmRuntimeApi + 'a>, CoreError> {
        Ok(Box::new(Borrowed(Arc::clone(&self.0))))
    }
}

/// 一次绑定内的模型接口：借用模型替身，绑定句柄只在这次调用内存活。
struct Borrowed(Arc<ScriptedModel>);

impl LlmRuntimeApi for Borrowed {
    fn prepare_call(
        &self,
        options: Option<PrepareCallOptions>,
        signal: Option<CancellationToken>,
    ) -> model_access_contracts::inference::RuntimeFuture<'_, PreparedCall> {
        self.0.prepare_call(options, signal)
    }

    fn model_context_window(
        &self,
        target: Option<ModelTargetOptions>,
    ) -> model_access_contracts::inference::RuntimeFuture<'_, ModelContextWindow> {
        self.0.model_context_window(target)
    }

    fn register_codec(
        &self,
        profile: ProtocolProfile,
        codec: Arc<dyn ProtocolCodec>,
    ) -> Result<model_access_contracts::inference::CodecHandle, CoreError> {
        self.0.register_codec(profile, codec)
    }
}

/// 一次性的分发后端：`stream` 取走闭包，`complete` 在本套件里不使用。
struct FixtureDispatch(Mutex<Option<Dispatch>>);

/// 分发函数：接收模型请求，返回内容块流。
type Dispatch = Box<dyn FnOnce(AdapterCall) -> ChunkStream + Send>;

impl model_access_contracts::inference::PreparedCallBackend for FixtureDispatch {
    fn stream(&self, input: AdapterCall) -> ChunkStream {
        self.0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take()
            .expect("one dispatch per prepared call")(input)
    }

    fn complete(
        &self,
        _input: AdapterCall,
    ) -> model_access_contracts::inference::PreparedCompletion<'_> {
        panic!("the agent loop must read the stream")
    }
}

/// 构造一次已经准备好的调用：分发时调用 `dispatch`。
fn prepared(dispatch: impl FnOnce(AdapterCall) -> ChunkStream + Send + 'static) -> PreparedCall {
    PreparedCall::new(
        ModelInfo {
            model: ModelRef {
                provider_id: Some(String::from("provider")),
                model_id: String::from("model"),
            },
            capabilities: ModelCapabilities::default(),
        },
        model_access_contracts::inference::RetryHint {
            max_attempts: NonZeroU32::MIN,
        },
        None,
        FixtureDispatch(Mutex::new(Some(Box::new(dispatch)))),
    )
}

// ---------------------------------------------------------------------------
// 宿主
// ---------------------------------------------------------------------------

/// 一次端到端装配：替身服务、两个插件和它们的句柄。
///
/// 宿主必须在测试期间保持存活，否则插件的运行上下文会提前关闭。
pub struct EndToEndHost {
    /// Cordis 运行时；只持有，不读取。
    _host: Runtime,
    /// Runtime 插件的代次；只持有，随宿主一起存活。
    _runtime_activation: cordis_plugin_sdk::FiberHandle,
    /// execution-plans 插件的代次；只持有，随宿主一起存活。
    _goal_activation: Activation,
    /// 会话服务替身：Runtime 向它写入消息。
    sessions: FakeSession,
    /// 模型替身：统计请求次数。
    model: ScriptedModel,
    /// 评估器替身：测试改变它的脚本，或者等它开始运行。
    evaluator: FakeEvaluator,
    /// Runtime 发布的服务：查询状态、中断。
    runtime: Arc<AgentRuntimeService>,
    /// goal 的业务接口。
    goal: Arc<GoalService>,
    /// 工具运行时替身：测试用它断言模型调用了哪些目标工具。
    tools: FakeToolRuntime,
}

impl EndToEndHost {
    /// 装配宿主：发布替身服务，挂载 Runtime 插件，再挂载 execution-plans 插件。
    ///
    /// 模型固定按“每一次运行里声明一次完成”回答（见 [`ScriptedModel`]）；`evaluator` 决定评估的
    /// 结论和时机，它经插件配置注入。
    pub async fn start(evaluator: FakeEvaluator) -> Self {
        let host = Runtime::new(tokio::runtime::Handle::current());
        let sessions = FakeSession::new();
        let model = ScriptedModel::default().reading(sessions.clone());
        let meta = FakeSessionMeta::new();
        let tools = FakeToolRuntime::new();
        publish_service(
            &host,
            Arc::new(ContextService {
                api: Box::new(TestContext::default().reading(sessions.clone())),
            }),
        )
        .await;
        publish_service(&host, sessions.service()).await;
        publish_service(&host, meta_service(meta)).await;
        publish_service(&host, tool_runtime_service(tools.clone())).await;
        publish_service(
            &host,
            Arc::new(model_access_contracts::LlmRuntimeService::new(ApiBinder(
                Arc::new(model.clone()),
            ))),
        )
        .await;

        // Runtime 插件带上工具授权域启动，才能执行工具；execution-plans 把两个目标工具注册到
        // 同一个授权域的根作用域下。
        let authority = Arc::new(ToolAuthority::new());
        host.context()
            .plugin(codeagent_plugin_session_state::SessionStatePlugin, ())
            .await
            .unwrap();
        let runtime_activation = host
            .context()
            .plugin(AgentRuntimePlugin, Some(Arc::clone(&authority)))
            .await
            .expect("the agent runtime plugin is mounted");
        // Runtime 的服务发布在宿主的服务目录里，execution-plans 从根上下文取得它，与宿主的装配
        // 相同。测试自己调用 Runtime 时需要原始的 `Arc`，这里从同一份发布上取。
        let runtime = original_service::<AgentRuntimeService>(&host);

        let goal_activation = Factory
            .activate(
                &host.context(),
                ExecutionPlansPlugin,
                ExecutionPlansConfig {
                    tool_authority: authority,
                    evaluator: Some(Arc::new(evaluator.clone())),
                    workflow: None,
                },
            )
            .await
            .expect("the execution plans plugin is mounted");
        let goal = original_service::<GoalServiceHandle>(&host);
        Self {
            _host: host,
            _runtime_activation: runtime_activation,
            _goal_activation: goal_activation,
            sessions,
            model,
            evaluator,
            runtime,
            goal: Arc::clone(&goal.0),
            tools,
        }
    }

    /// 工具运行时替身：模型调用过的工具名，按调用顺序。
    ///
    /// 用例用它直接断言“模型确实调用了 `update_goal`”，而不只是从目标的状态推断。
    pub fn tools(&self) -> FakeToolRuntime {
        self.tools.clone()
    }

    /// goal 的业务接口。
    pub fn goal_service(&self) -> Arc<GoalService> {
        Arc::clone(&self.goal)
    }

    /// Runtime 的服务：测试用它调用 `abort`。
    pub fn runtime(&self) -> Arc<AgentRuntimeService> {
        Arc::clone(&self.runtime)
    }

    /// 评估器替身：测试用它改变评估的结论，或者等评估开始。
    pub fn evaluator(&self) -> FakeEvaluator {
        self.evaluator.clone()
    }

    /// 模型替身：测试用它统计请求次数。
    pub fn model(&self) -> ScriptedModel {
        self.model.clone()
    }

    /// 等到会话 `s` 的实例回到空闲，上限 30 秒。
    ///
    /// 续推启动的 Run 不是调用方等待的那条提交，它的结束只能通过对外状态观察。
    pub async fn wait_until_idle(&self) {
        tokio::time::timeout(WAIT_TIMEOUT, async {
            loop {
                let status = self
                    .runtime
                    .api
                    .status(&"s".into())
                    .expect("the session has an instance");
                if status.agent_state.status == VisibilityStatus::Idle {
                    return;
                }
                tokio::time::sleep(WAIT_POLL).await;
            }
        })
        .await
        .expect("the instance must become idle");
    }

    /// 启动过的 Run 数。
    ///
    /// Loop 为每次 Run 写入一条角色为用户的输入消息，所以用户消息的条数就是启动过的 Run 数。
    pub fn run_count(&self) -> usize {
        self.sessions.count_user_messages()
    }

    /// 系统来源的输入数：由续推启动的 Run 的条数。
    pub fn system_input_count(&self) -> usize {
        self.sessions
            .count_of_meta(INPUT_ORIGIN_META_KEY, INPUT_ORIGIN_SYSTEM)
    }
}

/// 取一个已经发布的服务的原始 `Arc`。
///
/// 测试基座要把 Runtime 的服务再发布到根上下文上（插件从根上下文取得它），所以这里需要原始
/// 的 `Arc`，而不是只在一次调用里有效的引用。
fn original_service<S: Service>(host: &Runtime) -> Arc<S> {
    let context = host.context();
    context
        .get::<S>()
        .expect("the service is published")
        .trace(context.clone())
        .original()
        .clone()
}

/// 发布一个已经构造好的服务。
struct Provides<S: Service>(Arc<S>);

impl<S: Service> Plugin for Provides<S> {
    type Config = ();
    type Input = ();
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        S::NAME
    }

    fn prepare(&self, (): ()) -> Result<(), Infallible> {
        Ok(())
    }

    fn inject(&self, _input: &()) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(&self, context: PluginRunContext, _input: &()) -> Result<(), io::Error> {
        context
            .provide(Arc::clone(&self.0))
            .map(|_| ())
            .map_err(|_| io::Error::other("a fake service could not be published"))
    }
}

/// 把服务槽登记为**空**的插件：注入声明被满足，但读取方拿到“未发布”。
///
/// 用它表达“必需服务缺席”：依赖门禁对空槽位放行，插件的 `apply` 才会真的读到“未发布”。只不
/// 发布这个服务的话，插件会停在等待依赖上，`apply` 根本不运行。写法照
/// `agent-coordination/tests/support/cordis.rs` 的 `ProvidesEmpty`。
pub struct ProvidesEmpty<S: Service>(std::marker::PhantomData<S>);

impl<S: Service> Default for ProvidesEmpty<S> {
    fn default() -> Self {
        Self(std::marker::PhantomData)
    }
}

impl<S: Service> Plugin for ProvidesEmpty<S> {
    type Config = ();
    type Input = ();
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        S::NAME
    }

    fn prepare(&self, (): ()) -> Result<(), Infallible> {
        Ok(())
    }

    fn inject(&self, _input: &()) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(&self, context: PluginRunContext, _input: &()) -> Result<(), io::Error> {
        context
            .provide_optional::<S>(None)
            .map(|_| ())
            .map_err(|_| io::Error::other("the empty fake slot could not be published"))
    }
}

/// 发布一个已经构造好的服务，作为不依赖任何服务的插件。
pub async fn publish_service<S: Service>(host: &Runtime, service: Arc<S>) {
    host.context()
        .plugin(Provides(service), ())
        .await
        .expect("a fake service is published");
}

/// 把一个服务槽登记为空，作为不依赖任何服务的插件。
pub async fn publish_empty_slot<S: Service>(host: &Runtime) {
    host.context()
        .plugin(ProvidesEmpty::<S>::default(), ())
        .await
        .expect("an empty service slot is published");
}
