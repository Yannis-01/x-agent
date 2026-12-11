//! `context-attachments`：累加式 waterfall 收集、静态段写入顺序、注入决策与自留项。

mod support;

use context_management_contracts::session::MessageExt;
use context_management_contracts::session::{ConversationMessageExt, MessageHeadExt};
use std::convert::Infallible;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, RwLock, RwLockReadGuard, RwLockWriteGuard};
use std::time::Duration;

use codeagent_plugin_session_management::codeagent::context_attachments::ContextAttachments;
use codeagent_plugin_session_management::codeagent::context_attachments::SessionWriteError;
use codeagent_plugin_session_management::plugin::codeagent::context_attachments::ContextAttachmentsPlugin;
use context_management_contracts::context::context_attachments::attachment_subtype;
// 静态段的快照仍用旧的 `collect_type` 字段构造，只有测试夹具需要这个弃用枚举。
#[allow(deprecated)]
use context_management_contracts::context::context_attachments::{
    AttachmentCollectPayload, AttachmentCollectPhase, AttachmentCollectRequest, AttachmentContext,
    CollectType, ContextAttachmentsApi, StaticAttachmentProvider,
};
use context_management_contracts::context::context_token_meter::{
    AttachmentEstimator, CategoryOpts, ContextTokenMeterApi, ContextWindowLimits, CountTokensError,
    MeterError, NormalizedTokenUsage, TokenCategory, TokenDetails, TokenEstimate,
};
use context_management_contracts::context::service::ContextTokenMeterService;
use context_management_contracts::context::service::context_attachments::AttachmentCollectEvent;
use context_management_contracts::pending_deps::QuerySource;
use context_management_contracts::pending_deps::ToolsContext;
use context_management_contracts::session::service::SessionService;
use context_management_contracts::session::{AttachmentMessage, AttachmentMessageExt};
use context_management_contracts::session::{
    ConversationMessage, Message, MessageBlock, MessageHead, MessageId, MessageWriteError,
};
use cordis_plugin_sdk::{
    CallbackError, Context, Event, FiberHandle, InjectSpec, Listener, ListenerOptions, Plugin,
    PluginRunContext, ResourceError, Runtime, Service, sdk::FunctionPlugin,
};
use core_contracts::ModelRef;
use core_contracts::{CancellationToken, SessionId, TurnId};
use serde_json::json;
use support::FakeSession;

static ENV_LOCK: RwLock<()> = RwLock::new(());

enum EnvLock {
    Shared(#[allow(dead_code)] RwLockReadGuard<'static, ()>),
    Exclusive(#[allow(dead_code)] RwLockWriteGuard<'static, ()>),
}

struct Harness {
    _run_fiber: FiberHandle,
    _subscribe_fiber: FiberHandle,
    _meter: Option<FiberHandle>,
    root: Context,
    fake: Arc<FakeSession>,
    attachments: ContextAttachments,
    _runtime: Runtime,
    _env: EnvLock,
}

async fn harness(exclusive_env: bool) -> Harness {
    let env = if exclusive_env {
        EnvLock::Exclusive(
            ENV_LOCK
                .write()
                .unwrap_or_else(|poisoned| poisoned.into_inner()),
        )
    } else {
        EnvLock::Shared(
            ENV_LOCK
                .read()
                .unwrap_or_else(|poisoned| poisoned.into_inner()),
        )
    };
    let (runtime, root) = support::runtime();
    let fake = Arc::new(FakeSession::new());
    let (run, run_fiber) = support::plugin_run_context(&root).await;
    let service = Arc::new(SessionService {
        api: Box::new((*fake).clone()),
    });
    let attachments = Arc::new(ContextAttachments::new(service, run));
    // 与插件装配一致：自留项经 context/attachments 收集事件产出。
    let (subscribe_run, subscribe_fiber) = support::plugin_run_context(&root).await;
    ContextAttachments::subscribe_self_retained(&attachments, &subscribe_run).unwrap();
    let attachments = (*attachments).clone();
    Harness {
        _run_fiber: run_fiber,
        _subscribe_fiber: subscribe_fiber,
        _meter: None,
        root,
        fake,
        attachments,
        _runtime: runtime,
        _env: env,
    }
}

async fn harness_with_meter(exclusive_env: bool, meter: FakeMeter) -> Harness {
    let env = if exclusive_env {
        EnvLock::Exclusive(
            ENV_LOCK
                .write()
                .unwrap_or_else(|poisoned| poisoned.into_inner()),
        )
    } else {
        EnvLock::Shared(
            ENV_LOCK
                .read()
                .unwrap_or_else(|poisoned| poisoned.into_inner()),
        )
    };
    let (runtime, root) = support::runtime();
    let meter = root.plugin(FakeMeterPlugin, Arc::new(meter)).await.unwrap();
    let fake = Arc::new(FakeSession::new());
    let (run, run_fiber) = support::plugin_run_context(&root).await;
    let service = Arc::new(SessionService {
        api: Box::new((*fake).clone()),
    });
    let attachments = Arc::new(ContextAttachments::new(service, run));
    // 与插件装配一致：自留项经 context/attachments 收集事件产出。
    let (subscribe_run, subscribe_fiber) = support::plugin_run_context(&root).await;
    ContextAttachments::subscribe_self_retained(&attachments, &subscribe_run).unwrap();
    let attachments = (*attachments).clone();
    Harness {
        _run_fiber: run_fiber,
        _subscribe_fiber: subscribe_fiber,
        _meter: Some(meter),
        root,
        fake,
        attachments,
        _runtime: runtime,
        _env: env,
    }
}

/// 测试用附件的提供方类型：文件类附件。
const FILE_SUBTYPE: &str = "file";
/// 测试用附件的提供方类型：文档类附件。
const DOCUMENT_SUBTYPE: &str = "document";

/// 文本附件：`subtype` 是提供方类型，`s` 是附件内容。
fn text_attachment(subtype: &str, s: &str) -> AttachmentMessage {
    AttachmentMessage::new(subtype, serde_json::Value::String(s.to_string()))
}

/// 非字符串内容的附件：内容是一个数字。
fn binary_attachment(subtype: &str) -> AttachmentMessage {
    AttachmentMessage::new(subtype, json!(7_u32))
}

/// 消息是否为指定提供方类型的附件消息。
fn is_attachment_of(message: &Message, subtype: &str) -> bool {
    matches!(message, Message::Attachment(body) if body.subtype.as_str() == subtype)
}

/// 消息是否为主线程自留项（跨日通知、上下文用量、输出用量）。
fn is_self_retained(message: &Message) -> bool {
    message.provider().is_some_and(|body| {
        matches!(
            body.subtype.as_str(),
            attachment_subtype::DATE_CHANGE
                | attachment_subtype::TOKEN_USAGE
                | attachment_subtype::OUTPUT_TOKEN_USAGE
        )
    })
}

/// 会话里收集到的附件文本，按消息顺序；自留项不在此列。
fn attachment_texts(messages: &[Message]) -> Vec<String> {
    messages
        .iter()
        .filter(|message| !is_self_retained(message))
        .map(|message| {
            assert!(
                matches!(message, Message::Attachment(_)),
                "收集到的附件一律以附件消息写入会话"
            );
            message
                .provider()
                .and_then(|body| body.content.as_str())
                .expect("attachment carries text content")
                .to_string()
        })
        .collect()
}

/// 收集到的原始附件的文本，按顺序。
fn raw_attachment_texts(attachments: &[AttachmentMessage]) -> Vec<String> {
    attachments
        .iter()
        .map(|attachment| {
            attachment
                .content
                .as_str()
                .expect("attachment carries text content")
                .to_string()
        })
        .collect()
}

/// 会话里的一条用户消息；`id` 与 `uuid` 都是 `user-{text}`。
fn user_message(text: &str) -> Message {
    let mut body = ConversationMessage::new(vec![MessageBlock::Text {
        text: text.to_string(),
    }]);
    body.head = MessageHead {
        id: MessageId(format!("user-{text}")),
        uuid: format!("user-{text}"),
        ..MessageHead::new()
    };
    Message::User(body)
}

/// 收集触发请求的载荷：执行侧在生命周期节点上发出，携带时机、输入、来源与取消信号。
fn collect_request(
    session_id: &SessionId,
    phase: AttachmentCollectPhase,
    query_source: &str,
    cancellation: CancellationToken,
) -> AttachmentCollectRequest {
    AttachmentCollectRequest {
        session_id: session_id.clone(),
        query_source: QuerySource(query_source.to_string()),
        model: support::model_ref("test-model"),
        cancellation,
        phase,
    }
}

/// 主线程来源的轮次开始触发：自留项按主线程注入。
fn turn_start_request(session_id: &SessionId) -> AttachmentCollectRequest {
    collect_request(
        session_id,
        AttachmentCollectPhase::TurnStart {
            turn_id: TurnId::new("turn-test"),
        },
        "main",
        CancellationToken::new(),
    )
}

/// 主线程来源的轮次结束触发。
fn turn_end_request(session_id: &SessionId) -> AttachmentCollectRequest {
    collect_request(
        session_id,
        AttachmentCollectPhase::TurnEnd {
            turn_id: TurnId::new("turn-test"),
        },
        "main",
        CancellationToken::new(),
    )
}

/// 主线程来源的用户输入提交触发。
fn user_prompt_request(session_id: &SessionId) -> AttachmentCollectRequest {
    collect_request(
        session_id,
        AttachmentCollectPhase::UserPromptSubmit {
            prompt: agent_runtime_contracts::execution_and_scheduling::Prompt::text("hi"),
        },
        "main",
        CancellationToken::new(),
    )
}

/// 组装期收集的载荷：由 context 组装请求时构造。
fn assembly_payload(session_id: &SessionId) -> AttachmentCollectPayload {
    AttachmentCollectPayload {
        session_id: session_id.clone(),
        query_source: QuerySource("main".to_string()),
        model: support::model_ref("test-model"),
        messages: Vec::new(),
        cancellation: CancellationToken::new(),
        phase: AttachmentCollectPhase::ContextAssembly {
            context_window: 0,
            max_input: 0,
            max_output: 0,
        },
        attachments: Vec::new(),
    }
}
/// 阶段标签：断言订阅方看到的时机。
fn phase_label(phase: &AttachmentCollectPhase) -> &'static str {
    match phase {
        AttachmentCollectPhase::UserPromptSubmit { .. } => "user_prompt_submit",
        AttachmentCollectPhase::TurnStart { .. } => "turn_start",
        AttachmentCollectPhase::TurnEnd { .. } => "turn_end",
        AttachmentCollectPhase::ContextAssembly { .. } => "context_assembly",
    }
}

async fn listen<E: Event>(
    root: &Context,
    name: &'static str,
    listener: Listener<E>,
) -> FiberHandle {
    root.plugin(
        FunctionPlugin::new(name, move |ctx: PluginRunContext, _: Arc<()>| {
            ctx.on(listener.clone().options(ListenerOptions::global()))
                .unwrap();
            async { Ok::<_, Infallible>(()) }
        }),
        (),
    )
    .await
    .unwrap()
}

/// 挂一个累加式 Mapper：把自己的附件追加到载荷后原样返回。
async fn collector(
    root: &Context,
    name: &'static str,
    f: impl Fn(&AttachmentCollectPayload) -> Vec<AttachmentMessage> + Send + Sync + 'static,
) -> FiberHandle {
    listen(
        root,
        name,
        Listener::<AttachmentCollectEvent>::mapper(move |_, mut payload| {
            let extra = f(&payload);
            payload.attachments.extend(extra);
            async move { Ok(payload) }
        }),
    )
    .await
}

#[derive(Clone, Copy)]
struct FakeMeter {
    per_message_tokens: u64,
    window: Option<u64>,
    last_usage: Option<NormalizedTokenUsage>,
}

impl ContextTokenMeterApi for FakeMeter {
    fn get_token(
        &self,
        _session_id: &SessionId,
        messages: &[Message],
        _tools: &ToolsContext,
        _model: &ModelRef,
        _input_only: bool,
    ) -> Result<u64, MeterError> {
        Ok(messages.len() as u64 * self.per_message_tokens)
    }

    fn estimate_text(&self, text: &str, _model: &ModelRef) -> Result<u64, MeterError> {
        Ok((text.chars().count() / 4) as u64)
    }

    fn estimate_messages(
        &self,
        messages: &[Message],
        _model: &ModelRef,
    ) -> Result<u64, MeterError> {
        Ok(messages.len() as u64 * self.per_message_tokens)
    }

    fn estimate_tools(&self, tools: &ToolsContext, _model: &ModelRef) -> Result<u64, MeterError> {
        Ok(tools.definitions.len() as u64 * self.per_message_tokens)
    }

    fn estimate_attachment(
        &self,
        _attachment: &AttachmentMessage,
        _model: &ModelRef,
    ) -> Result<TokenEstimate, MeterError> {
        Ok(TokenEstimate {
            tokens: self.per_message_tokens,
            estimator_id: "fake".into(),
        })
    }

    fn get_last_api_usage(
        &self,
        _session_id: &SessionId,
        _messages: &[Message],
    ) -> Result<Option<NormalizedTokenUsage>, MeterError> {
        Ok(self.last_usage)
    }

    fn get_effective_context_window_size(
        &self,
        _session_id: &SessionId,
        _model: &ModelRef,
    ) -> Result<ContextWindowLimits, MeterError> {
        let window = self
            .window
            .ok_or_else(|| MeterError::EstimateFailed("window unknown".to_string()))?;
        Ok(ContextWindowLimits {
            context_window: window,
            max_input: window,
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

    fn get_token_category(
        &self,
        _session_id: &SessionId,
        category: TokenCategory,
        _opts: &CategoryOpts,
    ) -> Result<u64, MeterError> {
        Err(MeterError::EstimateFailed(format!(
            "no provider for {category:?}"
        )))
    }

    fn get_token_details(
        &self,
        _session_id: &SessionId,
        _model: &ModelRef,
    ) -> Result<TokenDetails, MeterError> {
        Err(MeterError::EstimateFailed(
            "token details have no provider".to_string(),
        ))
    }

    fn count_tokens_via_api(
        &self,
        _session_id: &SessionId,
        _messages: &[Message],
        _tools: Option<&ToolsContext>,
    ) -> Result<u64, CountTokensError> {
        Err(CountTokensError::ApiUnavailable)
    }
}

struct FakeMeterPlugin;

impl Plugin for FakeMeterPlugin {
    type Config = Arc<FakeMeter>;
    type Input = Arc<FakeMeter>;
    type PrepareError = Infallible;
    type ApplyError = ResourceError;

    fn name(&self) -> &str {
        ContextTokenMeterService::NAME
    }

    fn prepare(&self, meter: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(meter)
    }

    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(
        &self,
        context: PluginRunContext,
        meter: &Self::Input,
    ) -> Result<(), ResourceError> {
        context.provide(Arc::new(ContextTokenMeterService {
            api: Box::new(**meter),
        }))?;
        Ok(())
    }
}

async fn mount_meter(root: &Context, meter: FakeMeter) -> FiberHandle {
    root.plugin(FakeMeterPlugin, Arc::new(meter)).await.unwrap()
}

fn static_section(text: &'static str) -> Arc<StaticAttachmentProvider> {
    Arc::new(move |_context: &AttachmentContext| Ok(vec![text_attachment(FILE_SUBTYPE, text)]))
}

#[path = "codeagent_context_attachments/collection.rs"]
mod collection;
#[path = "codeagent_context_attachments/injection.rs"]
mod injection;
#[path = "codeagent_context_attachments/lifecycle.rs"]
mod lifecycle;
#[path = "codeagent_context_attachments/plugin_wiring.rs"]
mod plugin_wiring;
#[path = "codeagent_context_attachments/render_cache.rs"]
mod render_cache;
#[path = "codeagent_context_attachments/static.rs"]
mod static_cases;
