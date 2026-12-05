//! `context-attachments`：累加式 waterfall 收集、静态段写入顺序、注入决策与自留项。

mod support;

use std::convert::Infallible;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, RwLock, RwLockReadGuard, RwLockWriteGuard};
use std::time::Duration;

use codeagent_plugin_session_management::codeagent::context_attachments::ContextAttachments;
use codeagent_plugin_session_management::plugin::codeagent::context_attachments::ContextAttachmentsPlugin;
use context_management_contracts::context::context_attachments::{
    Attachment, AttachmentCollectScope, AttachmentContext, AttachmentSerializeService,
    AttachmentType, AttachmentsCollectPayload, CollectType, ContextAttachmentsApi,
    SessionCreateEvent, SessionRestoreEvent, SessionWriteError, StaticAttachmentProvider,
};
use context_management_contracts::context::context_token_meter::{
    AttachmentEstimator, CategoryOpts, ContextTokenMeterApi, ContextWindowLimits, CountTokensError,
    MeterError, NormalizedTokenUsage, TokenCategory, TokenDetails, TokenEstimate,
};
use context_management_contracts::context::service::context_attachments::AttachmentsCollectEvent;
use context_management_contracts::context::service::{
    ContextAttachmentsService, ContextTokenMeterService,
};
use context_management_contracts::pending_deps::ToolsContext;
use context_management_contracts::pending_deps::{QuerySource, ToolUseContext};
use context_management_contracts::pending_deps::{TurnEndEvent, TurnEndPayload, TurnStartPayload};
use context_management_contracts::session::service::{SessionService, SessionStateRestoredEvent};
use context_management_contracts::session::{
    Message, MessageBlock, MessageId, MessageKind, MessageRole, MessageWriteError, SessionError,
    SessionRestoreSource, SessionStateRestoredPayload,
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
    let attachments = ContextAttachments::new(service, run);
    Harness {
        _run_fiber: run_fiber,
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
    let attachments = ContextAttachments::new(service, run);
    Harness {
        _run_fiber: run_fiber,
        _meter: Some(meter),
        root,
        fake,
        attachments,
        _runtime: runtime,
        _env: env,
    }
}

fn text_attachment(t: AttachmentType, s: &str) -> Attachment {
    Attachment {
        r#type: t,
        content: Arc::new(s.to_string()),
    }
}

fn binary_attachment(t: AttachmentType) -> Attachment {
    Attachment {
        r#type: t,
        content: Arc::new(7u32),
    }
}

struct TextSerializer;

impl AttachmentSerializeService for TextSerializer {
    fn serialize_attachment(&self, attachment: &Attachment) -> Result<Message, SessionError> {
        let text = attachment
            .content
            .downcast_ref::<String>()
            .ok_or_else(|| SessionError::InvalidInput("text only".to_string()))?;
        let id = uuid::Uuid::new_v4().to_string();
        Ok(Message {
            id: MessageId(id.clone()),
            uuid: id,
            role: MessageRole::User,
            kind: MessageKind::Attachment,
            content: vec![MessageBlock::Attachment(json!({
                "type": attachment.r#type,
                "content": text,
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
}

fn is_self_retained(message: &Message) -> bool {
    message.content.iter().any(|block| match block {
        MessageBlock::Attachment(value) => matches!(
            value["type"].as_str(),
            Some("date_change" | "token_usage" | "output_token_usage")
        ),
        _ => false,
    })
}

fn attachment_texts(messages: &[Message]) -> Vec<String> {
    messages
        .iter()
        .filter(|message| !is_self_retained(message))
        .map(|message| {
            assert_eq!(message.kind, MessageKind::Attachment);
            assert_eq!(message.role, MessageRole::User);
            match message.content.as_slice() {
                [MessageBlock::Attachment(value)] => value["content"]
                    .as_str()
                    .expect("attachment carries text content")
                    .to_string(),
                other => panic!("expected a single attachment block, got {other:?}"),
            }
        })
        .collect()
}

fn raw_attachment_texts(attachments: &[Attachment]) -> Vec<String> {
    attachments
        .iter()
        .map(|attachment| {
            attachment
                .content
                .downcast_ref::<String>()
                .expect("attachment carries text content")
                .clone()
        })
        .collect()
}

fn user_message(text: &str) -> Message {
    Message {
        id: MessageId(format!("user-{text}")),
        uuid: format!("user-{text}"),
        role: MessageRole::User,
        kind: MessageKind::Conversation,
        content: vec![MessageBlock::Text(text.to_string())],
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

fn tool_ctx(agent: Option<&str>) -> ToolUseContext {
    ToolUseContext {
        cancellation: CancellationToken::new(),
        agent_id: agent.map(Into::into),
    }
}

fn turn_start(session_id: &SessionId, input: &str, messages: Vec<Message>) -> TurnStartPayload {
    TurnStartPayload {
        session_id: session_id.clone(),
        turn_id: TurnId::new("turn-test"),
        model: support::model_ref("test-model"),
        input: input.to_string(),
        tool_use_context: tool_ctx(None),
        ide_selection: None,
        queued_commands: Vec::new(),
        messages,
        query_source: QuerySource("test".to_string()),
    }
}

fn turn_end(session_id: &SessionId, agent: Option<&str>) -> TurnEndPayload {
    TurnEndPayload {
        session_id: session_id.clone(),
        turn_id: TurnId::new("turn-test"),
        model: support::model_ref("test-model"),
        tool_use_context: tool_ctx(agent),
        messages: Vec::new(),
        query_source: QuerySource("test".to_string()),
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
    f: impl Fn(&AttachmentsCollectPayload) -> Vec<Attachment> + Send + Sync + 'static,
) -> FiberHandle {
    listen(
        root,
        name,
        Listener::<AttachmentsCollectEvent>::mapper(move |_, mut payload| {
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
        _attachment: &Attachment,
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
    Arc::new(move |_context: &AttachmentContext| vec![text_attachment(AttachmentType::File, text)])
}

#[path = "codeagent_context_attachments/collection.rs"]
mod collection;
#[path = "codeagent_context_attachments/injection.rs"]
mod injection;
#[path = "codeagent_context_attachments/lifecycle.rs"]
mod lifecycle;
#[path = "codeagent_context_attachments/static.rs"]
mod static_cases;
