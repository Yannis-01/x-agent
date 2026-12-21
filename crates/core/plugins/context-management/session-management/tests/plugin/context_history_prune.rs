//! context-history-prune 的 Cordis 适配：`BeforeTurnStart` 投影写回、`session-management/compact/completed` 重置
//! 裁剪周期、会话关闭清理周期状态，以及服务发布。

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

/// 集成测试固定阈值：断言档位与压力比例时不受宿主默认值影响。
fn test_thresholds() -> PressureThresholds {
    PressureThresholds::new(0.4, 0.6)
}

use agent_runtime_contracts::execution_and_scheduling::ModelRef as AgentModelRef;
use agent_runtime_contracts::execution_and_scheduling::{
    AgentContext, AgentPresenter, LoopPayload,
};
use agent_runtime_contracts::services::execution_and_scheduling::events::LoopLifecycleWaterfall;
use agent_runtime_contracts::services::execution_and_scheduling::{
    LoopLifecycleHook, LoopLifecycleStage,
};
use codeagent_plugin_session_management::codeagent::context_history_prune::PressureThresholds;
use codeagent_plugin_session_management::codeagent::event_envelope::envelope_for;
use codeagent_plugin_session_management::plugin::codeagent::context_history_prune::ContextHistoryPrunePlugin;
use context_management_contracts::EventEnvelope;
use context_management_contracts::ToolCallId;
use context_management_contracts::context::ContextTokenMeterApi;
use context_management_contracts::context::context_history_prune::PruneDecision;
use context_management_contracts::context::context_history_prune::{CycleState, HistoryPruneStage};
use context_management_contracts::context::context_token_meter::{
    AttachmentEstimator, CategoryOpts, ContextWindowLimits, CountTokensError, MeterError,
    NormalizedTokenUsage, TokenCategory, TokenDetails, TokenEstimate,
};
use context_management_contracts::context::service::{
    ContextHistoryPruneService, ContextTokenMeterService,
};
use context_management_contracts::session::service::{SessionClosedEvent, SessionService};
use context_management_contracts::session::{
    AttachmentMessage, ConversationMessageExt, CreateSessionParams, Message, MessageBlock,
    MessageRevision, SessionApi, SessionClosedPayload,
};
use context_management_contracts::session_management::compact::{
    CleanupReason, CompactCompletedArgs, CompactTrigger,
};
use context_management_contracts::session_management::service::compact::CompactCompletedEvent;
use cordis_plugin_sdk::sdk::FunctionPlugin;
use cordis_plugin_sdk::{Context, PluginRunContext, ResourceError, Service};
use core_contracts::{ModelRef, SessionId};
use model_access_contracts::inference::ToolSchema;
use serde_json::json;

use super::support;

/// 压力固定为 `tokens / 100000` 的假计量服务。
#[derive(Clone)]
struct FakeMeter {
    tokens: Arc<AtomicU64>,
}

impl ContextTokenMeterApi for FakeMeter {
    fn get_token(
        &self,
        _session_id: &SessionId,
        _messages: &[Message],
        _tools: &[ToolSchema],
        _model: &ModelRef,
        _input_only: bool,
    ) -> Result<u64, MeterError> {
        Ok(self.tokens.load(Ordering::SeqCst))
    }

    fn estimate_text(&self, _text: &str, _model: &ModelRef) -> Result<u64, MeterError> {
        Ok(self.tokens.load(Ordering::SeqCst))
    }

    fn estimate_messages(
        &self,
        _messages: &[Message],
        _model: &ModelRef,
    ) -> Result<u64, MeterError> {
        Ok(self.tokens.load(Ordering::SeqCst))
    }

    fn estimate_tools(&self, _tools: &[ToolSchema], _model: &ModelRef) -> Result<u64, MeterError> {
        Err(MeterError::EstimateFailed("test".to_owned()))
    }

    fn estimate_attachment(
        &self,
        _attachment: &AttachmentMessage,
        _model: &ModelRef,
    ) -> Result<TokenEstimate, MeterError> {
        Err(MeterError::EstimateFailed("test".to_owned()))
    }

    fn get_last_api_usage(
        &self,
        _session_id: &SessionId,
        _messages: &[Message],
    ) -> Result<Option<NormalizedTokenUsage>, MeterError> {
        Ok(None)
    }

    fn get_effective_context_window_size(
        &self,
        _session_id: &SessionId,
        _model: &ModelRef,
    ) -> Result<ContextWindowLimits, MeterError> {
        Ok(ContextWindowLimits {
            context_window: 100_000_u64,
            max_input: 100_000_u64,
            max_output: 0_u64,
        })
    }

    fn register_attachment_estimate(
        &self,
        _attachment_type: &str,
        _estimator: Box<dyn AttachmentEstimator>,
    ) -> Result<(), MeterError> {
        Err(MeterError::AlreadyRegistered)
    }

    fn get_token_category(
        &self,
        _session_id: &SessionId,
        _category: TokenCategory,
        _opts: &CategoryOpts,
    ) -> Result<u64, MeterError> {
        Err(MeterError::EstimateFailed("test".to_owned()))
    }

    fn get_token_details(
        &self,
        _session_id: &SessionId,
        _model: &ModelRef,
    ) -> Result<TokenDetails, MeterError> {
        Ok(TokenDetails::default())
    }

    fn count_tokens_via_api(
        &self,
        _session_id: &SessionId,
        _messages: &[Message],
        _tools: Option<&[ToolSchema]>,
    ) -> Result<u64, CountTokensError> {
        Err(CountTokensError::ApiUnavailable)
    }
}

fn model() -> ModelRef {
    support::model_ref("model-x")
}

fn agent_model() -> AgentModelRef {
    AgentModelRef::new("test", "model-x")
}

async fn mount_meter(root: &Context, tokens: Arc<AtomicU64>) {
    let meter = FakeMeter { tokens };
    root.plugin(
        FunctionPlugin::new(
            "test.history-prune-meter",
            move |run: PluginRunContext, meter: Arc<FakeMeter>| async move {
                run.provide(Arc::new(ContextTokenMeterService {
                    api: Box::new((*meter).clone()),
                }))?;
                Ok::<_, ResourceError>(())
            },
        ),
        meter,
    )
    .await
    .unwrap();
}

fn user_text(text: &str) -> Message {
    support::user_message("u", text)
}

fn tool_use() -> Message {
    Message::Assistant(ConversationMessageExt::new(vec![MessageBlock::ToolUse {
        id: ToolCallId::new("tool-1".to_owned()),
        name: "Read".to_owned(),
        input: json!({"file_path": "src/lib.rs"}),
    }]))
}

fn long_read_result() -> Message {
    Message::Tool(ConversationMessageExt::new(vec![
        MessageBlock::ToolResult {
            tool_use_id: ToolCallId::new("tool-1".to_owned()),
            content: serde_json::Value::String("a".repeat(10_000_usize)),
            is_error: false,
        },
    ]))
}

/// 旧 Read 结果 + 其后 12 个用户轮：结果落在软档保护窗口之外。
fn messages_with_old_read_result() -> Vec<Message> {
    let mut messages = vec![user_text("old prompt"), tool_use(), long_read_result()];
    for index in 0_usize..12_usize {
        messages.push(user_text(&format!("later prompt {index}")));
    }
    messages
}

async fn create_session(session: &support::FakeSession, id: &SessionId) {
    session
        .create_session(CreateSessionParams {
            session_id: Some(id.clone()),
            ..Default::default()
        })
        .await
        .unwrap();
}

async fn append_all(session: &support::FakeSession, id: &SessionId, messages: Vec<Message>) {
    for message in messages {
        session.append_message(id, message, None).await.unwrap();
    }
}

fn cycle_state(root: &Context, session_id: &SessionId) -> CycleState {
    root.get::<ContextHistoryPruneService>()
        .expect("history-prune service must be published")
        .call(|service, _| service.api.cycle_state(session_id))
        .expect("cycle state lookup must succeed")
}

fn compact_completed(session_id: &SessionId) -> EventEnvelope<CompactCompletedArgs> {
    envelope_for::<CompactCompletedEvent, _>(
        session_id,
        CompactCompletedArgs {
            operation_id: "operation-1".to_owned(),
            reason: CleanupReason::CompactCompleted,
            trigger: CompactTrigger::Manual,
            query_source: context_management_contracts::QuerySource("compact".to_owned()),
            revision: MessageRevision {
                revision_id: "revision-1".to_owned(),
            },
        },
    )
}

#[tokio::test]
async fn before_turn_start_projects_and_marks_the_cycle() {
    let (_runtime, root) = support::runtime();
    let tokens = Arc::new(AtomicU64::new(41_000_u64));
    let session = Arc::new(support::FakeSession::new());
    root.plugin(support::FakeSessionPlugin, session.clone())
        .await
        .unwrap();
    mount_meter(&root, Arc::clone(&tokens)).await;
    root.plugin(ContextHistoryPrunePlugin, test_thresholds())
        .await
        .unwrap();

    let session_id = SessionId::from("s1");
    create_session(&session, &session_id).await;
    for message in messages_with_old_read_result() {
        session
            .append_message(&session_id, message, None)
            .await
            .unwrap();
    }

    let hook = LoopLifecycleHook {
        session_id: session_id.clone(),
        run_id: "run-1".into(),
        turn_id: Some("turn-1".into()),
        stage: LoopLifecycleStage::BeforeTurnStart,
        payload: LoopPayload {
            agent_context: Arc::new(AgentContext {
                presenter: AgentPresenter {
                    model: Some(agent_model()),
                    ..Default::default()
                },
                ..Default::default()
            }),
            ..Default::default()
        },
        run_usage: Default::default(),
        turn_usage: None,
    };
    root.waterfall::<LoopLifecycleWaterfall, _, _>(hook, |_| async move {
        Ok::<_, cordis_plugin_sdk::CallbackError>(LoopPayload::default())
    })
    .await
    .expect("waterfall dispatch must succeed");

    // 视图里的旧结果被裁成头 + 标记 + 尾，且副本非持久化。
    let view = session.get_session_messages(&session_id, None).unwrap();
    let pruned = view
        .messages
        .iter()
        .find_map(|message| match message {
            Message::Tool(body) => body.content.iter().find_map(|block| match block {
                MessageBlock::ToolResult { content, .. } => content.as_str().map(str::to_owned),
                _ => None,
            }),
            _ => None,
        })
        .expect("pruned tool result");
    assert!(pruned.contains("history pruned"));
    assert!(cycle_state(&root, &session_id).soft_applied);

    // 压力回落后软档粘性仍然生效。
    tokens.store(10_000_u64, Ordering::SeqCst);
    let service = root
        .get::<ContextHistoryPruneService>()
        .expect("service published");
    let sticky =
        service
            .call_async({
                let session_id = session_id.clone();
                let model = model();
                move |service, _| async move {
                    service.api.on_turn_start(&session_id, &model).await.stage
                }
            })
            .await
            .expect("turn-start evaluation must succeed");
    assert_eq!(sticky, HistoryPruneStage::Soft);

    // 压缩完成事件无条件重置周期；此后同样的低压力不再裁剪。
    root.emit::<CompactCompletedEvent>(compact_completed(&session_id))
        .expect("compact completed emit must succeed");
    assert_eq!(cycle_state(&root, &session_id), CycleState::default());
    let after =
        root.get::<ContextHistoryPruneService>()
            .expect("service published")
            .call_async({
                let session_id = session_id.clone();
                let model = model();
                move |service, _| async move {
                    service.api.on_turn_start(&session_id, &model).await.stage
                }
            })
            .await
            .expect("turn-start evaluation must succeed");
    assert_eq!(after, HistoryPruneStage::None);
    assert_eq!(
        PruneDecision::Noop(
            context_management_contracts::context::context_history_prune::NoopReason::BelowThreshold
        )
        .stage(),
        HistoryPruneStage::None
    );
}

#[tokio::test]
async fn session_close_drops_the_cycle_state() {
    let (_runtime, root) = support::runtime();
    let tokens = Arc::new(AtomicU64::new(61_000_u64));
    let session = Arc::new(support::FakeSession::new());
    root.plugin(support::FakeSessionPlugin, session.clone())
        .await
        .unwrap();
    mount_meter(&root, Arc::clone(&tokens)).await;
    root.plugin(ContextHistoryPrunePlugin, test_thresholds())
        .await
        .unwrap();

    let session_id = SessionId::from("s2");
    create_session(&session, &session_id).await;
    append_all(&session, &session_id, messages_with_old_read_result()).await;
    let stage =
        root.get::<ContextHistoryPruneService>()
            .expect("service published")
            .call_async({
                let session_id = session_id.clone();
                let model = model();
                move |service, _| async move {
                    service.api.on_turn_start(&session_id, &model).await.stage
                }
            })
            .await
            .expect("turn-start evaluation must succeed");
    assert_eq!(stage, HistoryPruneStage::Hard);
    let state = cycle_state(&root, &session_id);
    assert!(state.soft_applied && state.hard_applied);

    root.emit::<SessionClosedEvent>(envelope_for::<SessionClosedEvent, _>(
        &session_id.clone(),
        SessionClosedPayload {
            cwd: None,
            reason: context_management_contracts::session::SessionCloseReason::Other,
            parent_session_id: None,
            parent_type: None,
        },
    ))
    .expect("session closed emit must succeed");
    assert_eq!(cycle_state(&root, &session_id), CycleState::default());
}

#[tokio::test]
async fn missing_meter_keeps_the_view_untouched() {
    let (_runtime, root) = support::runtime();
    let session = Arc::new(support::FakeSession::new());
    root.plugin(support::FakeSessionPlugin, session.clone())
        .await
        .unwrap();
    root.plugin(ContextHistoryPrunePlugin, test_thresholds())
        .await
        .unwrap();

    let session_id = SessionId::from("s3");
    create_session(&session, &session_id).await;
    append_all(&session, &session_id, messages_with_old_read_result()).await;
    let original = session.get_session_messages(&session_id, None).unwrap();
    let original_len = original.messages.len();
    let stage =
        root.get::<ContextHistoryPruneService>()
            .expect("service published")
            .call_async({
                let session_id = session_id.clone();
                let model = model();
                move |service, _| async move {
                    service.api.on_turn_start(&session_id, &model).await.stage
                }
            })
            .await
            .expect("turn-start evaluation must succeed");
    assert_eq!(stage, HistoryPruneStage::None);
    let after = session.get_session_messages(&session_id, None).unwrap();
    assert_eq!(after.messages.len(), original_len);
    let text_of = |messages: &[Message]| {
        messages
            .iter()
            .find_map(|message| match message {
                Message::Tool(body) => body.content.iter().find_map(|block| match block {
                    MessageBlock::ToolResult { content, .. } => content.as_str().map(str::to_owned),
                    _ => None,
                }),
                _ => None,
            })
            .expect("long read result")
    };
    assert_eq!(text_of(&after.messages), text_of(&original.messages));
    assert_eq!(cycle_state(&root, &session_id), CycleState::default());
}

#[tokio::test]
async fn plugin_publishes_the_contract_service() {
    let (_runtime, root) = support::runtime();
    let session = Arc::new(support::FakeSession::new());
    root.plugin(support::FakeSessionPlugin, session)
        .await
        .unwrap();
    root.plugin(ContextHistoryPrunePlugin, test_thresholds())
        .await
        .unwrap();
    assert_eq!(
        ContextHistoryPruneService::NAME,
        "codeagent.context.history-prune"
    );
    assert!(root.get::<ContextHistoryPruneService>().is_ok());
}

/// 真实 `Session` + 真实内存转录后端发布成 `SessionService`：黑盒验证插件对真实持久化栈的行为。
struct RealSessionPlugin;

impl cordis_plugin_sdk::Plugin for RealSessionPlugin {
    type Config = Arc<codeagent_plugin_session_management::codeagent::session::Session>;
    type Input = Self::Config;
    type PrepareError = std::convert::Infallible;
    type ApplyError = ResourceError;

    fn name(&self) -> &str {
        SessionService::NAME
    }

    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(config)
    }

    fn inject(&self, _: &Self::Input) -> cordis_plugin_sdk::InjectSpec {
        cordis_plugin_sdk::InjectSpec::none()
    }

    async fn apply(
        &self,
        context: PluginRunContext,
        session: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        context.provide(Arc::new(SessionService {
            api: Box::new((**session).clone()) as Box<dyn SessionApi>,
        }))?;
        Ok(())
    }
}

/// 黑盒：真实会话服务 + 真实转录后端。`BeforeTurnStart` 投影后内存视图被裁剪，
/// 而转录里既没有裁剪标记也没有 replace 操作条目——重启重放得到原文。
#[tokio::test]
async fn real_session_projection_never_reaches_the_transcript() {
    let (_runtime, root) = support::runtime();
    let tokens = Arc::new(AtomicU64::new(41_000_u64));
    let dir = tempfile::tempdir().unwrap();
    let backend = crate::support::InMemoryBackend::new();
    let (transcript, pending) = crate::support::transcript_service_with_pending(&backend);
    let session = Arc::new(
        codeagent_plugin_session_management::codeagent::session::Session::new(
            transcript,
            crate::support::meta_service().0,
            Arc::new(crate::support::RecordingEventSink {
                events: Arc::default(),
                fail: Arc::default(),
             bindings: Arc::default(),
         }),
            crate::support::test_config(dir.path()),
            pending,
        ),
    );
    root.plugin(RealSessionPlugin, session.clone())
        .await
        .unwrap();
    mount_meter(&root, Arc::clone(&tokens)).await;
    root.plugin(ContextHistoryPrunePlugin, test_thresholds())
        .await
        .unwrap();

    let session_id = SessionId::from("real");
    session
        .create_session(CreateSessionParams {
            session_id: Some(session_id.clone()),
            ..Default::default()
        })
        .await
        .unwrap();
    for message in messages_with_old_read_result() {
        session
            .append_message(&session_id, message, None)
            .await
            .unwrap();
    }

    let hook = LoopLifecycleHook {
        session_id: session_id.clone(),
        run_id: "run-1".into(),
        turn_id: Some("turn-1".into()),
        stage: LoopLifecycleStage::BeforeTurnStart,
        payload: LoopPayload {
            agent_context: Arc::new(AgentContext {
                presenter: AgentPresenter {
                    model: Some(agent_model()),
                    ..Default::default()
                },
                ..Default::default()
            }),
            ..Default::default()
        },
        run_usage: Default::default(),
        turn_usage: None,
    };
    root.waterfall::<LoopLifecycleWaterfall, _, _>(hook, |_| async move {
        Ok::<_, cordis_plugin_sdk::CallbackError>(LoopPayload::default())
    })
    .await
    .expect("waterfall dispatch must succeed");

    // 内存视图已裁剪。
    let view = session.get_session_messages(&session_id, None).unwrap();
    let pruned = view
        .messages
        .iter()
        .find_map(|message| match message {
            Message::Tool(body) => body.content.iter().find_map(|block| match block {
                MessageBlock::ToolResult { content, .. } => content.as_str().map(str::to_owned),
                _ => None,
            }),
            _ => None,
        })
        .expect("pruned tool result");
    assert!(pruned.contains("history pruned"));

    // 转录里没有裁剪标记，也没有 replace 操作条目。
    let disk = backend.entries(&session_id);
    let dump = serde_json::to_string(&disk).unwrap();
    assert!(!dump.contains("history pruned"), "投影不能写进转录");
    assert!(!dump.contains("\"replace\""), "视图投影不能写操作条目");
}
