//! compact-auto 的 Cordis 适配：订阅 loop-stage 的 TurnStart 做阈值触发与余量告警的事件驱动测试。

mod support;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use agent_runtime_contracts::TurnAdmissionScope;
use agent_runtime_contracts::execution_and_scheduling::ids::RunId;
use agent_runtime_contracts::services::execution_and_scheduling::{
    LoopStage, LoopStageEvent, LoopStageNotification,
};
use codeagent_plugin_session_management::codeagent::compact_auto::config::AutoCompactConfig;
use codeagent_plugin_session_management::plugin::codeagent::compact_auto::CompactAutoPlugin;
use context_management_contracts::BoxFuture;
use context_management_contracts::context::ContextTokenMeterApi;
use context_management_contracts::context::context_token_meter::{
    AttachmentEstimator, CategoryOpts, ContextWindowLimits, CountTokensError, MeterError,
    NormalizedTokenUsage, TokenCategory, TokenDetails, TokenEstimate,
};
use context_management_contracts::context::service::ContextTokenMeterService;
use context_management_contracts::pending_deps::ToolsContext;
use context_management_contracts::pending_deps::{QuerySource, ToolUseContext};
use context_management_contracts::session::service::SessionClosedEvent;
use context_management_contracts::session::{
    Message, MessageBlock, MessageId, MessageKind, MessageRevision, MessageRole,
    SessionClosedPayload,
};
use context_management_contracts::session_management::compact::TokenWarningState;
use context_management_contracts::session_management::compact::{
    CompactApi, CompactEngine, CompactError, CompactRequest, CompactTrigger, CompactionCommitted,
    CompactionDelta, CompactionEndReason, CompactionEnded, CompactionFailure, CompactionStarted,
};
use context_management_contracts::session_management::pending_deps::TurnStartPayload;
use context_management_contracts::session_management::service::compact::compact_auto::TokenWarningStateChangedEvent;
use context_management_contracts::session_management::service::compact::{
    CompactAutoService, CompactService, CompactionDeltaEvent, CompactionEndedEvent,
    CompactionStartedEvent,
};
use cordis_plugin_sdk::sdk::FunctionPlugin;
use cordis_plugin_sdk::{Listener, ListenerOptions, PluginRunContext, ResourceError, Service};
use core_contracts::{CancellationToken, ModelRef, ModelRole, ModelRouteScope, SessionId, TurnId};
use model_access_contracts::inference::{
    CodecHandle, LlmRuntimeApi, ModelContextWindow, ModelTargetOptions, PrepareCallOptions,
    PreparedCall, ProtocolCodec, ProtocolProfile, RuntimeFuture,
};
use model_access_contracts::{LlmRuntimeBinder, LlmRuntimeService};
use model_access_contracts::{ModelSelectionBackend, ModelSelectionError, SessionModelChoice};
use model_selection_contracts::services::ModelSelector;

#[derive(Clone)]
struct FakeMeter {
    tokens: u64,
    window: u64,
}

impl ContextTokenMeterApi for FakeMeter {
    fn get_token(
        &self,
        _session_id: &SessionId,
        _messages: &[Message],
        _tools: &ToolsContext,
        _model: &ModelRef,
        _input_only: bool,
    ) -> Result<u64, MeterError> {
        Ok(self.tokens)
    }

    fn get_effective_context_window_size(
        &self,
        _session_id: &SessionId,
        _model: &ModelRef,
    ) -> Result<ContextWindowLimits, MeterError> {
        Ok(ContextWindowLimits {
            context_window: self.window,
            max_input: self.window,
            max_output: 0,
        })
    }

    fn estimate_text(&self, _text: &str, _model: &ModelRef) -> Result<u64, MeterError> {
        Err(MeterError::EstimateFailed("test".to_owned()))
    }

    fn estimate_messages(
        &self,
        _messages: &[Message],
        _model: &ModelRef,
    ) -> Result<u64, MeterError> {
        Err(MeterError::EstimateFailed("test".to_owned()))
    }

    fn estimate_tools(&self, _tools: &ToolsContext, _model: &ModelRef) -> Result<u64, MeterError> {
        Err(MeterError::EstimateFailed("test".to_owned()))
    }

    fn estimate_attachment(
        &self,
        _attachment: &context_management_contracts::context::context_attachments::Attachment,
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
        _tools: Option<&ToolsContext>,
    ) -> Result<u64, CountTokensError> {
        Err(CountTokensError::ApiUnavailable)
    }
}

#[derive(Clone, Copy)]
struct FakeSelector {
    current_unavailable: bool,
}

impl ModelSelectionBackend for FakeSelector {
    fn current(
        &self,
        _session_id: &str,
        _scope: TurnAdmissionScope<'_>,
    ) -> Result<SessionModelChoice, ModelSelectionError> {
        if self.current_unavailable {
            return Err(ModelSelectionError::ModelUnavailable);
        }
        Ok(SessionModelChoice {
            model: ModelRef {
                provider_id: "test".to_owned(),
                model_id: "model-a".to_owned(),
            },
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
        unimplemented!()
    }

    fn restore_default(
        &self,
        _session_id: &str,
        _scope: TurnAdmissionScope<'_>,
    ) -> Result<ModelRef, ModelSelectionError> {
        unimplemented!()
    }

    fn resolve_role(
        &self,
        _role: ModelRole,
        _session_id: Option<&str>,
        _scope: TurnAdmissionScope<'_>,
    ) -> Result<ModelRef, ModelSelectionError> {
        unimplemented!()
    }

    fn default_preference(
        &self,
        _scope: TurnAdmissionScope<'_>,
    ) -> Result<Option<ModelRef>, ModelSelectionError> {
        unimplemented!()
    }

    fn set_default(
        &self,
        _scope: TurnAdmissionScope<'_>,
        _model: Option<&ModelRef>,
    ) -> Result<(), ModelSelectionError> {
        unimplemented!()
    }

    fn initial_model(
        &self,
        _scope: TurnAdmissionScope<'_>,
    ) -> Result<ModelRef, ModelSelectionError> {
        Ok(ModelRef {
            provider_id: "test".to_owned(),
            model_id: "model-a".to_owned(),
        })
    }

    fn initial_model_for(
        &self,
        _scope: TurnAdmissionScope<'_>,
        _routes: &ModelRouteScope,
    ) -> Result<ModelRef, ModelSelectionError> {
        unimplemented!()
    }
}

#[derive(Clone, Copy)]
enum FakeResult {
    Success,
    Aborted,
    Failed,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct RequestRecord {
    trigger: CompactTrigger,
    model: String,
    instructions: Option<String>,
}

#[derive(Clone)]
struct FakeCompact {
    requests: Arc<Mutex<Vec<RequestRecord>>>,
    result: Arc<Mutex<FakeResult>>,
    gate: Arc<Mutex<Option<tokio::sync::oneshot::Receiver<()>>>>,
}

impl FakeCompact {
    fn requests(&self) -> Vec<RequestRecord> {
        self.requests.lock().unwrap().clone()
    }
}

impl CompactApi for FakeCompact {
    fn request_compaction<'a>(
        &'a self,
        _session_id: &'a SessionId,
        request: CompactRequest,
    ) -> BoxFuture<'a, Result<CompactionCommitted, CompactionFailure>> {
        self.requests.lock().unwrap().push(RequestRecord {
            trigger: request.trigger,
            model: request.model.model_id,
            instructions: request.custom_instructions,
        });
        let result = *self.result.lock().unwrap();
        let gate = self.gate.lock().unwrap().take();
        Box::pin(async move {
            if let Some(gate) = gate {
                let _ = gate.await;
            }
            match result {
                FakeResult::Success => Ok(CompactionCommitted {
                    revision: MessageRevision {
                        revision_id: "2".to_owned(),
                    },
                    operation_id: "op".to_owned(),
                    summary_text: "summary".to_owned(),
                }),
                FakeResult::Aborted => Err(CompactionFailure::Aborted {
                    operation_id: "op".to_owned(),
                }),
                FakeResult::Failed => Err(CompactionFailure::Failed {
                    error: "engine unavailable".to_owned(),
                    operation_id: "op".to_owned(),
                }),
            }
        })
    }

    fn generate_summary<'a>(
        &'a self,
        _session_id: &'a SessionId,
        _request: CompactRequest,
    ) -> BoxFuture<'a, Result<String, CompactError>> {
        Box::pin(async { Err(CompactError::Engine("not used".to_owned())) })
    }

    fn register_engine(&self, _engine: Box<dyn CompactEngine>) -> Result<(), CompactError> {
        Ok(())
    }
}

fn config() -> AutoCompactConfig {
    AutoCompactConfig {
        auto_enabled: true,
        disabled: false,
        pct_override: None,
        window_override: None,
        blocking_limit_override: None,
    }
}

/// 只声明上下文窗口的模型替身；推理与编解码注册不应被自动压缩触达。
#[derive(Clone)]
struct WindowModel(u32);

impl LlmRuntimeBinder for WindowModel {
    fn bind<'a>(
        &'a self,
        _: core_contracts::CallContext,
        _: Option<&'a ModelRouteScope>,
    ) -> Result<Box<dyn LlmRuntimeApi + 'a>, model_access_contracts::inference::CoreError> {
        Ok(Box::new(self.clone()))
    }
}

impl LlmRuntimeApi for WindowModel {
    fn prepare_call(
        &self,
        _: Option<PrepareCallOptions>,
        _: Option<CancellationToken>,
    ) -> RuntimeFuture<'_, PreparedCall> {
        Box::pin(async { unreachable!("auto compaction only queries the context window") })
    }

    fn model_context_window(
        &self,
        _: Option<ModelTargetOptions>,
    ) -> RuntimeFuture<'_, ModelContextWindow> {
        Box::pin(async move {
            Ok(ModelContextWindow {
                model: ModelRef {
                    provider_id: "test".to_owned(),
                    model_id: "model-a".to_owned(),
                },
                context_window: self.0,
                max_input_tokens: None,
                max_output_tokens: None,
            })
        })
    }

    fn register_codec(
        &self,
        _: ProtocolProfile,
        _: Arc<dyn ProtocolCodec>,
    ) -> Result<CodecHandle, model_access_contracts::inference::CoreError> {
        unreachable!("auto compaction does not register codecs")
    }
}

async fn mount_window_model(root: &cordis_plugin_sdk::Context, window: u32) {
    root.plugin(
        FunctionPlugin::new(
            "test.window-model",
            move |run: PluginRunContext, service: Arc<LlmRuntimeService>| async move {
                run.provide(service)?;
                Ok::<_, ResourceError>(())
            },
        ),
        LlmRuntimeService::new(WindowModel(window)),
    )
    .await
    .unwrap();
}

fn turn_start(session: &SessionId, turn: &str, source: &str) -> TurnStartPayload {
    TurnStartPayload {
        session_id: session.clone(),
        turn_id: TurnId::new(turn),
        model: ModelRef {
            provider_id: "test".to_owned(),
            model_id: "model-a".to_owned(),
        },
        input: "hello".to_owned(),
        tool_use_context: ToolUseContext {
            cancellation: CancellationToken::new(),
            agent_id: None,
        },
        ide_selection: None,
        queued_commands: Vec::new(),
        messages: vec![Message {
            id: MessageId("m1".to_owned()),
            uuid: "uuid-1".to_owned(),
            role: MessageRole::User,
            kind: MessageKind::Conversation,
            content: vec![MessageBlock::Text("hello".to_owned())],
            timestamp: "2026-12-03T00:00:00Z".to_owned(),
            model_response_id: None,
            usage: None,
            synthesized: false,
            is_api_error: false,
            stop_reason: None,
            is_persist: true,
            is_mute: false,
            meta: Default::default(),
        }],
        // 旧测试仍构造来源标签；LoopStageEvent 入口不携带它。
        query_source: QuerySource(source.to_owned()),
    }
}

struct Harness {
    _runtime: cordis_plugin_sdk::Runtime,
    root: cordis_plugin_sdk::Context,
    compact: FakeCompact,
    warnings: Arc<Mutex<Vec<TokenWarningState>>>,
    started: Arc<Mutex<Vec<CompactionStarted>>>,
    deltas: Arc<Mutex<Vec<CompactionDelta>>>,
    ended: Arc<Mutex<Vec<CompactionEnded>>>,
}

async fn harness(
    config: AutoCompactConfig,
    tokens: u64,
    window: u64,
    result: FakeResult,
) -> Harness {
    harness_with_selector(config, tokens, window, result, false).await
}

async fn harness_with_selector(
    config: AutoCompactConfig,
    tokens: u64,
    window: u64,
    result: FakeResult,
    current_unavailable: bool,
) -> Harness {
    let (runtime, root) = support::runtime();
    mount_meter(&root, tokens, window).await;
    let compact = mount_compact(&root, result).await;
    mount_session(&root, "s").await;
    mount_selector(
        &root,
        FakeSelector {
            current_unavailable,
        },
    )
    .await;
    let warnings = mount_warning_listener(&root).await;
    let started = mount_started_listener(&root).await;
    let deltas = mount_delta_listener(&root).await;
    let ended = mount_ended_listener(&root).await;

    root.plugin(CompactAutoPlugin, config).await.unwrap();
    Harness {
        _runtime: runtime,
        root,
        compact,
        warnings,
        started,
        deltas,
        ended,
    }
}

async fn mount_session(root: &cordis_plugin_sdk::Context, session_id: &str) {
    let session = support::FakeSession::new();
    session.register(&SessionId::from(session_id));
    root.plugin(support::FakeSessionPlugin, Arc::new(session))
        .await
        .unwrap();
}

async fn mount_selector(root: &cordis_plugin_sdk::Context, selector: FakeSelector) {
    root.plugin(
        FunctionPlugin::new(
            "test.model-selector",
            move |run: PluginRunContext, selector: Arc<ModelSelector>| async move {
                run.provide(selector)?;
                Ok::<_, ResourceError>(())
            },
        ),
        ModelSelector::new(selector),
    )
    .await
    .unwrap();
}

async fn mount_meter(root: &cordis_plugin_sdk::Context, tokens: u64, window: u64) {
    let meter = FakeMeter { tokens, window };
    root.plugin(
        FunctionPlugin::new(
            "test.meter",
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

async fn mount_compact(root: &cordis_plugin_sdk::Context, result: FakeResult) -> FakeCompact {
    let compact = FakeCompact {
        requests: Arc::default(),
        result: Arc::new(Mutex::new(result)),
        gate: Arc::default(),
    };
    let published = compact.clone();
    root.plugin(
        FunctionPlugin::new(
            "test.compact",
            move |run: PluginRunContext, compact: Arc<FakeCompact>| async move {
                run.provide(Arc::new(CompactService {
                    api: Box::new((*compact).clone()),
                }))?;
                Ok::<_, ResourceError>(())
            },
        ),
        published,
    )
    .await
    .unwrap();
    compact
}

async fn mount_warning_listener(
    root: &cordis_plugin_sdk::Context,
) -> Arc<Mutex<Vec<TokenWarningState>>> {
    let warnings = Arc::new(Mutex::new(Vec::new()));
    let captured = Arc::clone(&warnings);
    root.plugin(
        FunctionPlugin::new("test.warnings", move |run: PluginRunContext, _: Arc<()>| {
            let captured = Arc::clone(&captured);
            async move {
                run.on(
                    Listener::<TokenWarningStateChangedEvent>::observer(move |_, args| {
                        captured.lock().unwrap().push(args.state);
                        async { Ok(()) }
                    })
                    .options(ListenerOptions::global()),
                )?;
                Ok::<_, ResourceError>(())
            }
        }),
        (),
    )
    .await
    .unwrap();
    warnings
}

async fn mount_started_listener(
    root: &cordis_plugin_sdk::Context,
) -> Arc<Mutex<Vec<CompactionStarted>>> {
    let started = Arc::new(Mutex::new(Vec::new()));
    let captured = Arc::clone(&started);
    root.plugin(
        FunctionPlugin::new(
            "test.compaction-started",
            move |run: PluginRunContext, _: Arc<()>| {
                let captured = Arc::clone(&captured);
                async move {
                    run.on(
                        Listener::<CompactionStartedEvent>::observer(move |_, args| {
                            captured.lock().unwrap().push(args);
                            async { Ok(()) }
                        })
                        .options(ListenerOptions::global()),
                    )?;
                    Ok::<_, ResourceError>(())
                }
            },
        ),
        (),
    )
    .await
    .unwrap();
    started
}

async fn mount_ended_listener(
    root: &cordis_plugin_sdk::Context,
) -> Arc<Mutex<Vec<CompactionEnded>>> {
    let ended = Arc::new(Mutex::new(Vec::new()));
    let captured = Arc::clone(&ended);
    root.plugin(
        FunctionPlugin::new(
            "test.compaction-ended",
            move |run: PluginRunContext, _: Arc<()>| {
                let captured = Arc::clone(&captured);
                async move {
                    run.on(
                        Listener::<CompactionEndedEvent>::around(move |_, args, next| {
                            captured.lock().unwrap().push(args.clone());
                            Box::pin(async move { next.run(args).await })
                        })
                        .options(ListenerOptions::global()),
                    )?;
                    Ok::<_, ResourceError>(())
                }
            },
        ),
        (),
    )
    .await
    .unwrap();
    ended
}

async fn mount_delta_listener(
    root: &cordis_plugin_sdk::Context,
) -> Arc<Mutex<Vec<CompactionDelta>>> {
    let deltas = Arc::new(Mutex::new(Vec::new()));
    let captured = Arc::clone(&deltas);
    root.plugin(
        FunctionPlugin::new(
            "test.compaction-delta",
            move |run: PluginRunContext, _: Arc<()>| {
                let captured = Arc::clone(&captured);
                async move {
                    run.on(
                        Listener::<CompactionDeltaEvent>::around(move |_, args, next| {
                            captured.lock().unwrap().push(args.clone());
                            Box::pin(async move { next.run(args).await })
                        })
                        .options(ListenerOptions::global()),
                    )?;
                    Ok::<_, ResourceError>(())
                }
            },
        ),
        (),
    )
    .await
    .unwrap();
    deltas
}

async fn emit(root: &cordis_plugin_sdk::Context, turn: TurnStartPayload) {
    root.emit::<LoopStageEvent>(LoopStageNotification {
        session_id: turn.session_id,
        run_id: RunId::new("r"),
        turn_id: Some(turn.turn_id),
        stage: LoopStage::TurnStart,
    })
    .unwrap();
    tokio::time::sleep(Duration::from_millis(20)).await;
}

#[tokio::test]
async fn loop_stage_turn_start_requests_compaction() {
    let harness = harness(config(), 190_000, 200_000, FakeResult::Success).await;
    let session = SessionId::from("s");

    harness
        .root
        .emit::<LoopStageEvent>(LoopStageNotification {
            session_id: session,
            run_id: RunId::new("r"),
            turn_id: Some(TurnId::new("r/1")),
            stage: LoopStage::TurnStart,
        })
        .unwrap();
    tokio::time::sleep(Duration::from_millis(50)).await;

    assert_eq!(
        harness.compact.requests(),
        vec![RequestRecord {
            trigger: CompactTrigger::Auto,
            model: "model-a".to_owned(),
            instructions: None,
        }]
    );
}

#[tokio::test]
async fn loop_stage_turn_start_falls_back_to_the_initial_model() {
    let harness =
        harness_with_selector(config(), 190_000, 200_000, FakeResult::Success, true).await;
    let session = SessionId::from("s");

    harness
        .root
        .emit::<LoopStageEvent>(LoopStageNotification {
            session_id: session,
            run_id: RunId::new("r"),
            turn_id: Some(TurnId::new("r/1")),
            stage: LoopStage::TurnStart,
        })
        .unwrap();
    tokio::time::sleep(Duration::from_millis(50)).await;

    assert_eq!(
        harness.compact.requests(),
        vec![RequestRecord {
            trigger: CompactTrigger::Auto,
            model: "model-a".to_owned(),
            instructions: None,
        }]
    );
}

#[tokio::test]
async fn below_the_threshold_only_publishes_the_warning_state() {
    let harness = harness(config(), 100_000, 200_000, FakeResult::Success).await;
    let session = SessionId::from("s");

    emit(
        &harness.root,
        turn_start(&session, "t1", "repl_main_thread"),
    )
    .await;

    let warnings = harness.warnings.lock().unwrap();
    assert_eq!(warnings.len(), 1);
    assert_eq!(warnings[0].percent_left, 50);
    assert!(harness.compact.requests().is_empty());
}

#[tokio::test]
async fn reaching_the_threshold_requests_an_auto_compaction() {
    let harness = harness(config(), 190_000, 200_000, FakeResult::Success).await;
    let session = SessionId::from("s");

    emit(
        &harness.root,
        turn_start(&session, "t1", "repl_main_thread"),
    )
    .await;

    let requests = harness.compact.requests();
    assert_eq!(
        requests,
        vec![RequestRecord {
            trigger: CompactTrigger::Auto,
            model: "model-a".to_owned(),
            instructions: None,
        }]
    );
    let warnings = harness.warnings.lock().unwrap();
    assert!(warnings[0].is_above_auto_compact_threshold);
}

#[tokio::test]
async fn successful_compaction_publishes_correlated_started_and_ended_events() {
    let harness = harness(config(), 190_000, 200_000, FakeResult::Success).await;
    let session = SessionId::from("s");

    emit(
        &harness.root,
        turn_start(&session, "t1", "repl_main_thread"),
    )
    .await;

    let started = harness.started.lock().unwrap();
    let deltas = harness.deltas.lock().unwrap();
    let ended = harness.ended.lock().unwrap();
    assert_eq!(started.len(), 1);
    assert_eq!(started[0].trigger, CompactTrigger::Auto);
    assert_eq!(deltas.len(), 1);
    assert_eq!(deltas[0].operation_id, started[0].operation_id);
    assert_eq!(deltas[0].text, "summary");
    assert_eq!(ended.len(), 1);
    assert_eq!(ended[0].operation_id, started[0].operation_id);
    assert_eq!(ended[0].reason, CompactionEndReason::Auto);
    assert_eq!(ended[0].error, None);
    assert_eq!(ended[0].pre_tokens, Some(190_000));
    assert_eq!(ended[0].summary_text.as_deref(), Some("summary"));
}

#[tokio::test]
async fn model_declared_context_window_prevents_auto_compaction() {
    let harness = harness(config(), 190_000, 200_000, FakeResult::Success).await;
    mount_window_model(&harness.root, 1_000_000).await;
    let session = SessionId::from("s");

    emit(
        &harness.root,
        turn_start(&session, "t1", "repl_main_thread"),
    )
    .await;

    assert!(
        harness.compact.requests().is_empty(),
        "190k tokens must not trigger against a model-declared 1M window"
    );
    assert!(harness.started.lock().unwrap().is_empty());
    let warnings = harness.warnings.lock().unwrap();
    assert!(!warnings[0].is_above_auto_compact_threshold);
}

#[tokio::test]
async fn lowering_model_declared_window_triggers_auto_compaction() {
    let harness = harness(config(), 90_000, 200_000, FakeResult::Success).await;
    mount_window_model(&harness.root, 80_000).await;
    let session = SessionId::from("s");

    emit(
        &harness.root,
        turn_start(&session, "t1", "repl_main_thread"),
    )
    .await;

    assert_eq!(
        harness.compact.requests().len(),
        1,
        "90k tokens must trigger against an 80k model window"
    );
    assert_eq!(harness.started.lock().unwrap().len(), 1);
    assert_eq!(harness.deltas.lock().unwrap().len(), 1);
    assert_eq!(harness.ended.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn failed_compaction_reports_the_engine_error_in_the_ended_event() {
    let harness = harness(config(), 190_000, 200_000, FakeResult::Failed).await;
    let session = SessionId::from("s");

    emit(
        &harness.root,
        turn_start(&session, "t1", "repl_main_thread"),
    )
    .await;

    let ended = harness.ended.lock().unwrap();
    assert_eq!(ended.len(), 1);
    assert_eq!(ended[0].reason, CompactionEndReason::Auto);
    assert_eq!(ended[0].error.as_deref(), Some("engine unavailable"));
}

#[tokio::test]
async fn disabling_auto_compaction_keeps_warnings_but_skips_the_request() {
    let mut options = config();
    options.auto_enabled = false;
    let harness = harness(options, 190_000, 200_000, FakeResult::Success).await;
    let session = SessionId::from("s");

    emit(
        &harness.root,
        turn_start(&session, "t1", "repl_main_thread"),
    )
    .await;

    assert!(harness.compact.requests().is_empty());
    let warnings = harness.warnings.lock().unwrap();
    assert!(!warnings[0].is_above_auto_compact_threshold);
    assert!(warnings[0].is_above_warning_threshold);
}

#[tokio::test]
async fn three_failures_open_the_session_breaker() {
    let harness = harness(config(), 190_000, 200_000, FakeResult::Failed).await;
    let session = SessionId::from("s");

    for turn in ["t1", "t2", "t3", "t4"] {
        emit(
            &harness.root,
            turn_start(&session, turn, "repl_main_thread"),
        )
        .await;
    }

    assert_eq!(harness.compact.requests().len(), 3);
}

#[tokio::test]
async fn aborted_compactions_do_not_count_toward_the_breaker() {
    let harness = harness(config(), 190_000, 200_000, FakeResult::Aborted).await;
    let session = SessionId::from("s");

    for turn in ["t1", "t2", "t3", "t4"] {
        emit(
            &harness.root,
            turn_start(&session, turn, "repl_main_thread"),
        )
        .await;
    }

    assert_eq!(harness.compact.requests().len(), 4);
}

#[tokio::test]
async fn closing_the_session_clears_its_breaker() {
    let harness = harness(config(), 190_000, 200_000, FakeResult::Failed).await;
    let session = SessionId::from("s");

    for turn in ["t1", "t2", "t3"] {
        emit(
            &harness.root,
            turn_start(&session, turn, "repl_main_thread"),
        )
        .await;
    }
    assert_eq!(harness.compact.requests().len(), 3);

    harness
        .root
        .emit::<SessionClosedEvent>(SessionClosedPayload {
            session_id: session.clone(),
        })
        .unwrap();
    tokio::time::sleep(Duration::from_millis(20)).await;

    emit(
        &harness.root,
        turn_start(&session, "t4", "repl_main_thread"),
    )
    .await;
    assert_eq!(harness.compact.requests().len(), 4);
}

#[tokio::test]
async fn closing_the_session_during_compaction_does_not_resurrect_tracking_state() {
    let harness = harness(config(), 190_000, 200_000, FakeResult::Failed).await;
    let session = SessionId::from("s");
    let (release, gate) = tokio::sync::oneshot::channel();
    *harness.compact.gate.lock().unwrap() = Some(gate);

    emit(
        &harness.root,
        turn_start(&session, "t1", "repl_main_thread"),
    )
    .await;
    harness
        .root
        .emit::<SessionClosedEvent>(SessionClosedPayload {
            session_id: session.clone(),
        })
        .unwrap();
    tokio::time::sleep(Duration::from_millis(20)).await;
    release.send(()).unwrap();
    tokio::time::sleep(Duration::from_millis(50)).await;

    for turn in ["t2", "t3", "t4"] {
        emit(
            &harness.root,
            turn_start(&session, turn, "repl_main_thread"),
        )
        .await;
    }

    // 若关闭后在途失败把状态复活，熔断会在 t4 之前打开，只有 3 次请求。
    assert_eq!(harness.compact.requests().len(), 4);
}

#[tokio::test]
async fn a_second_turn_start_while_compaction_is_in_flight_does_not_request_again() {
    let harness = harness(config(), 190_000, 200_000, FakeResult::Success).await;
    let session = SessionId::from("s");
    let (release, gate) = tokio::sync::oneshot::channel();
    *harness.compact.gate.lock().unwrap() = Some(gate);

    emit(
        &harness.root,
        turn_start(&session, "t1", "repl_main_thread"),
    )
    .await;
    emit(
        &harness.root,
        turn_start(&session, "t2", "repl_main_thread"),
    )
    .await;

    assert_eq!(harness.compact.requests().len(), 1);
    release.send(()).unwrap();
    tokio::time::sleep(Duration::from_millis(50)).await;
}

#[test]
fn plugin_name_is_the_contract_service_name() {
    assert_eq!(CompactAutoService::NAME, "codeagent.compact.auto");
}
