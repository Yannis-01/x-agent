//! compact-auto 的 Cordis 适配：agent loop 在轮次开始的生命周期 waterfall 上等待阈值触发、
//! 余量告警与压缩完成的事件驱动测试。

#[path = "codeagent_compact_auto/abort.rs"]
mod abort;
mod support;

use context_management_contracts::session::MessageExt;
use context_management_contracts::session::{ConversationMessageExt, MessageHeadExt};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use agent_runtime_contracts::execution_and_scheduling::ids::RunId;
use agent_runtime_contracts::execution_and_scheduling::{LoopPayload, UsageSummary};
use agent_runtime_contracts::services::execution_and_scheduling::events::{
    self as ev, EventEnvelope, LoopLifecycleWaterfall, LoopStageEvent,
};
use agent_runtime_contracts::services::execution_and_scheduling::{
    LoopLifecycleHook, LoopLifecycleStage, LoopStage, LoopStageNotification,
};
use codeagent_plugin_session_management::codeagent::compact_auto::config::AutoCompactConfig;
use codeagent_plugin_session_management::codeagent::event_envelope::envelope_for;
use codeagent_plugin_session_management::plugin::codeagent::compact_auto::CompactAutoPlugin;
use context_management_contracts::BoxFuture;
use context_management_contracts::context::ContextTokenMeterApi;
use context_management_contracts::context::context_token_meter::{
    AttachmentEstimator, CategoryOpts, ContextWindowLimits, CountTokensError, MeterError,
    NormalizedTokenUsage, TokenCategory, TokenDetails, TokenEstimate,
};
use context_management_contracts::context::service::ContextQueryResultEvent;
use context_management_contracts::context::service::ContextTokenMeterService;
use context_management_contracts::session::service::SessionClosedEvent;
use context_management_contracts::session::{
    ConversationMessage, Message, MessageBlock, MessageHead, MessageId, MessageRevision,
    SessionCloseReason, SessionClosedPayload,
};
use context_management_contracts::session_management::compact::TokenWarningState;
use context_management_contracts::session_management::compact::{
    CompactApi, CompactEngine, CompactError, CompactRequest, CompactTrigger, CompactionCommitted,
    CompactionDelta, CompactionEndReason, CompactionEnded, CompactionFailure, CompactionStarted,
};
use context_management_contracts::session_management::service::compact::compact_auto::TokenWarningStateChangedEvent;
use context_management_contracts::session_management::service::compact::{
    CompactAutoService, CompactService, CompactionDeltaEvent, CompactionEndedEvent,
    CompactionStartedEvent,
};
use cordis_plugin_sdk::Event;
use cordis_plugin_sdk::sdk::FunctionPlugin;
use cordis_plugin_sdk::{Listener, ListenerOptions, PluginRunContext, ResourceError, Service};
use core_contracts::{ModelRef, SessionId, TurnId};
use model_access_contracts::inference::ToolSchema;
use support::window_model::mount_window_model;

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
        _tools: &[ToolSchema],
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

    fn estimate_tools(&self, _tools: &[ToolSchema], _model: &ModelRef) -> Result<u64, MeterError> {
        Err(MeterError::EstimateFailed("test".to_owned()))
    }

    fn estimate_attachment(
        &self,
        _attachment: &context_management_contracts::session::AttachmentMessage,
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
        _tools: Option<&[ToolSchema]>,
    ) -> Result<u64, CountTokensError> {
        Err(CountTokensError::ApiUnavailable)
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
            let settled = async {
                if let Some(gate) = gate {
                    let _ = gate.await;
                }
                result
            };
            // 与压缩主流程一致：请求令牌被取消（Run 中止）时以 Aborted 结束，不再等待引擎。
            tokio::select! {
                biased;
                _ = request.cancellation.cancelled() => settle(FakeResult::Aborted),
                result = settled => settle(result),
            }
        })
    }

    fn generate_summary<'a>(
        &'a self,
        _session_id: &'a SessionId,
        _request: CompactRequest,
    ) -> BoxFuture<
        'a,
        Result<
            context_management_contracts::session_management::compact::CompactSummary,
            CompactError,
        >,
    > {
        Box::pin(async { Err(CompactError::Engine("not used".to_owned())) })
    }

    fn register_engine(&self, _engine: Box<dyn CompactEngine>) -> Result<(), CompactError> {
        Ok(())
    }
}

/// 压缩替身对一次请求的最终结果。
fn settle(result: FakeResult) -> Result<CompactionCommitted, CompactionFailure> {
    match result {
        FakeResult::Success => Ok(CompactionCommitted {
            revision: MessageRevision {
                revision_id: "2".to_owned(),
            },
            operation_id: "op".to_owned(),
            summary_text: "summary".to_owned(),
            trigger: CompactTrigger::Auto,
            pre_tokens: 0,
            messages_summarized: 0,
            preserved_segment: false,
            autocontinue: true,
        }),
        FakeResult::Aborted => Err(CompactionFailure::Aborted {
            operation_id: "op".to_owned(),
        }),
        FakeResult::Failed => Err(CompactionFailure::Failed {
            kind: "engine",
            error: "engine unavailable".to_owned(),
            operation_id: "op".to_owned(),
        }),
    }
}

fn config() -> AutoCompactConfig {
    AutoCompactConfig {
        auto_enabled: true,
        disabled: false,
        auto_compact_thrd: None,
        pct_override: None,
        window_override: None,
        blocking_limit_override: None,
    }
}

/// 会话里的一条用户消息。
fn user_message() -> Message {
    let mut body = ConversationMessage::new(vec![MessageBlock::Text {
        text: "hello".to_owned(),
    }]);
    body.head = MessageHead {
        id: MessageId("m1".to_owned()),
        uuid: "uuid-1".to_owned(),
        timestamp: "2026-12-03T00:00:00Z".to_owned(),
        ..MessageHead::new()
    };
    Message::User(body)
}

struct Harness {
    _runtime: cordis_plugin_sdk::Runtime,
    root: cordis_plugin_sdk::Context,
    session: support::FakeSession,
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
    harness_with_model_window(config, tokens, window, result, 200_000).await
}

async fn harness_with_model_window(
    config: AutoCompactConfig,
    tokens: u64,
    window: u64,
    result: FakeResult,
    model_window: u32,
) -> Harness {
    harness_with_setup(config, tokens, window, result, model_window, None)
        .await
        .0
}

/// 同 [`harness_with_model_window`]，但先挂载真实的用户设置插件：`settings` 是用户设置文件
/// 的内容（GlobalConfig 顶层字段）。返回的临时目录须存活到断言结束。
async fn harness_with_user_settings(
    config: AutoCompactConfig,
    tokens: u64,
    window: u64,
    result: FakeResult,
    model_window: u32,
    settings: &str,
) -> (Harness, tempfile::TempDir) {
    let (harness, dir) =
        harness_with_setup(config, tokens, window, result, model_window, Some(settings)).await;
    (
        harness,
        dir.expect("the settings directory should be retained"),
    )
}

async fn harness_with_setup(
    config: AutoCompactConfig,
    tokens: u64,
    window: u64,
    result: FakeResult,
    model_window: u32,
    settings: Option<&str>,
) -> (Harness, Option<tempfile::TempDir>) {
    let (runtime, root) = support::runtime();
    let settings_dir = match settings {
        Some(body) => Some(mount_user_settings(&root, body).await),
        None => None,
    };
    mount_meter(&root, tokens, window).await;
    let compact = mount_compact(&root, result).await;
    let session = mount_session(&root, "s").await;
    mount_window_model(&root, model_window).await;
    let warnings = mount_warning_listener(&root).await;
    let started = mount_started_listener(&root).await;
    let deltas = mount_delta_listener(&root).await;
    let ended = mount_ended_listener(&root).await;

    root.plugin(CompactAutoPlugin, config).await.unwrap();
    let harness = Harness {
        _runtime: runtime,
        root,
        session,
        compact,
        warnings,
        started,
        deltas,
        ended,
    };
    (harness, settings_dir)
}

/// 挂载真实的用户设置插件：设置文件写在临时目录下的 `settings/user/settings.json`。
async fn mount_user_settings(
    root: &cordis_plugin_sdk::Context,
    settings: &str,
) -> tempfile::TempDir {
    use codeagent_plugin_configuration_and_feature_flags::SettingsPlugin;
    use codeagent_plugin_configuration_and_feature_flags::settings::SettingsPaths;

    let dir = tempfile::tempdir().unwrap();
    let user_dir = dir.path().join("settings").join("user");
    std::fs::create_dir_all(&user_dir).unwrap();
    std::fs::write(user_dir.join("settings.json"), settings).unwrap();
    root.plugin(
        SettingsPlugin,
        Some(SettingsPaths {
            home_dir: dir.path().join("settings"),
            user_dir,
            additional_dir: None,
        }),
    )
    .await
    .unwrap();
    dir
}

async fn mount_session(
    root: &cordis_plugin_sdk::Context,
    session_id: &str,
) -> support::FakeSession {
    let session = support::FakeSession::new();
    session.register(&SessionId::from(session_id));
    let mut second = user_message();
    second.head_mut().id = MessageId("m2".to_owned());
    session.set_messages(vec![user_message(), second]);
    root.plugin(support::FakeSessionPlugin, Arc::new(session.clone()))
        .await
        .unwrap();
    session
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
                        captured.lock().unwrap().push(args.properties.state);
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
                            captured.lock().unwrap().push(args.properties);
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
                    run.on(Listener::<CompactionEndedEvent>::observer(move |_, args| {
                        captured.lock().unwrap().push(args.properties);
                        async { Ok(()) }
                    })
                    .options(ListenerOptions::global()))?;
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
                    run.on(Listener::<CompactionDeltaEvent>::observer(move |_, args| {
                        captured.lock().unwrap().push(args.properties);
                        async { Ok(()) }
                    })
                    .options(ListenerOptions::global()))?;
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

/// agent loop 开始一轮：等到生命周期 waterfall 返回，并断言链尾（随后的上下文装配）已执行。
async fn begin_turn(root: &cordis_plugin_sdk::Context, session: &SessionId, turn: &str) {
    assert!(
        before_turn_start(root, session, turn).await,
        "the turn start should always reach the context assembly"
    );
}

/// agent loop 在每个轮次开始前等待的生命周期 waterfall；链尾代表随后的上下文装配与
/// 模型请求。返回链尾是否已经执行。
async fn before_turn_start(
    root: &cordis_plugin_sdk::Context,
    session: &SessionId,
    turn: &str,
) -> bool {
    before_turn_start_of_run(root, session, turn, "r").await
}

/// 同 [`before_turn_start`]，本轮属于标识为 `run_id` 的 Run。
async fn before_turn_start_of_run(
    root: &cordis_plugin_sdk::Context,
    session: &SessionId,
    turn: &str,
    run_id: &str,
) -> bool {
    let reached_tail = Arc::new(AtomicBool::new(false));
    let hook = LoopLifecycleHook {
        session_id: session.clone(),
        run_id: RunId::new(run_id),
        turn_id: Some(TurnId::new(turn)),
        stage: LoopLifecycleStage::BeforeTurnStart,
        payload: LoopPayload::default(),
        // 用量字段不在本用例的关注点内，给中性值。
        run_usage: UsageSummary::default(),
        turn_usage: None,
    };
    let mark = Arc::clone(&reached_tail);
    root.waterfall::<LoopLifecycleWaterfall, _, _>(hook, move |hook| {
        let mark = Arc::clone(&mark);
        async move {
            mark.store(true, Ordering::SeqCst);
            Ok(hook.payload)
        }
    })
    .await
    .unwrap();
    reached_tail.load(Ordering::SeqCst)
}

/// 等到压缩替身收到 `count` 次请求；超时返回 `false`。
async fn wait_for_requests(compact: &FakeCompact, count: usize) -> bool {
    tokio::time::timeout(Duration::from_secs(5), async {
        while compact.requests().len() < count {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .is_ok()
}

/// 轮次开始的生命周期由 agent loop 逐个等待：自动压缩必须在放行之前完成，否则本轮的
/// 上下文装配读到的仍是压缩前的会话。
#[tokio::test]
async fn before_turn_start_waits_for_the_compaction_before_releasing_the_turn() {
    let harness = harness(config(), 190_000, 200_000, FakeResult::Success).await;
    let session = SessionId::from("s");
    let (release, gate) = tokio::sync::oneshot::channel();
    *harness.compact.gate.lock().unwrap() = Some(gate);

    let root = harness.root.clone();
    let turn = tokio::spawn(async move { before_turn_start(&root, &session, "r/2").await });

    // 压缩请求已经到达引擎，引擎还没有放行：生命周期必须仍在等待。
    assert!(
        wait_for_requests(&harness.compact, 1).await,
        "the turn start should request the compaction"
    );
    assert!(
        !turn.is_finished(),
        "the turn was released before the compaction finished"
    );
    assert!(harness.ended.lock().unwrap().is_empty());
    release.send(()).unwrap();

    let reached_tail = tokio::time::timeout(Duration::from_secs(5), turn)
        .await
        .expect("the turn start should resume once the compaction finished")
        .unwrap();
    assert!(reached_tail);
    assert_eq!(harness.ended.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn before_turn_start_requests_compaction() {
    let harness = harness(config(), 190_000, 200_000, FakeResult::Success).await;
    let session = SessionId::from("s");

    begin_turn(&harness.root, &session, "r/1").await;

    assert_eq!(
        harness.compact.requests(),
        vec![RequestRecord {
            trigger: CompactTrigger::Auto,
            model: "model-a".to_owned(),
            instructions: None,
        }]
    );
}

/// 构造一条轮次开始通知；外层与 agent-runtime 发布的一致，业务载荷在 `properties` 里。
fn turn_start_event(
    session_id: SessionId,
    turn_id: TurnId,
) -> EventEnvelope<LoopStageNotification> {
    EventEnvelope::new(
        "evt_compact_auto_test",
        LoopStageEvent::NAME,
        "2026-12-08T00:00:00.000Z",
        LoopStageNotification {
            session_id: session_id.clone(),
            run_id: RunId::new("r"),
            turn_id: Some(turn_id),
            stage: LoopStage::TurnStart,
        },
    )
    .with_source(ev::SOURCE)
    .with_session_id(session_id.to_string())
}

/// 轮次开始的通知只是观测事件：自动压缩只挂在 agent loop 等待的生命周期上。通知不等待
/// 订阅方，在它上面触发会让压缩发生在请求装配之后，或者在同一次轮次开始里执行两遍。
#[tokio::test]
async fn loop_stage_turn_start_does_not_request_a_compaction() {
    let harness = harness(config(), 190_000, 200_000, FakeResult::Success).await;
    let session = SessionId::from("s");

    harness
        .root
        .emit::<LoopStageEvent>(turn_start_event(session, TurnId::new("r/1")))
        .unwrap();
    tokio::time::sleep(Duration::from_millis(50)).await;

    assert!(harness.compact.requests().is_empty());
}

#[tokio::test]
async fn before_turn_start_skips_compaction_without_enough_messages() {
    let harness = harness(config(), 190_000, 200_000, FakeResult::Success).await;
    let session = SessionId::from("s");
    harness.session.set_messages(vec![user_message()]);

    begin_turn(&harness.root, &session, "r/1").await;

    assert!(harness.compact.requests().is_empty());
    assert!(harness.started.lock().unwrap().is_empty());
}

#[tokio::test]
async fn below_the_threshold_only_publishes_the_warning_state() {
    // 阈值口径读进程级环境变量：同一进程里有用例临时改写比例覆写，断言不触发压缩的
    // 用例须持锁串行，否则 100k 恰好落在被改写后的阈值上。
    let _env = support::env_lock::env_lock();
    let harness = harness(config(), 100_000, 200_000, FakeResult::Success).await;
    let session = SessionId::from("s");

    begin_turn(&harness.root, &session, "t1").await;

    let warnings = harness.warnings.lock().unwrap();
    assert_eq!(warnings.len(), 1);
    assert_eq!(warnings[0].percent_left, 50);
    assert!(harness.compact.requests().is_empty());
}

#[tokio::test]
async fn reaching_the_threshold_requests_an_auto_compaction() {
    let harness = harness(config(), 190_000, 200_000, FakeResult::Success).await;
    let session = SessionId::from("s");

    begin_turn(&harness.root, &session, "t1").await;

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

    begin_turn(&harness.root, &session, "t1").await;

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
    let harness =
        harness_with_model_window(config(), 190_000, 200_000, FakeResult::Success, 1_000_000).await;
    let session = SessionId::from("s");

    begin_turn(&harness.root, &session, "t1").await;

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
    let harness =
        harness_with_model_window(config(), 90_000, 200_000, FakeResult::Success, 80_000).await;
    let session = SessionId::from("s");

    begin_turn(&harness.root, &session, "t1").await;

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

    begin_turn(&harness.root, &session, "t1").await;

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

    begin_turn(&harness.root, &session, "t1").await;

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
        begin_turn(&harness.root, &session, turn).await;
    }

    assert_eq!(harness.compact.requests().len(), 3);
}

#[tokio::test]
async fn aborted_compactions_do_not_count_toward_the_breaker() {
    let harness = harness(config(), 190_000, 200_000, FakeResult::Aborted).await;
    let session = SessionId::from("s");

    for turn in ["t1", "t2", "t3", "t4"] {
        begin_turn(&harness.root, &session, turn).await;
    }

    assert_eq!(harness.compact.requests().len(), 4);
}

#[tokio::test]
async fn closing_the_session_clears_its_breaker() {
    let harness = harness(config(), 190_000, 200_000, FakeResult::Failed).await;
    let session = SessionId::from("s");

    for turn in ["t1", "t2", "t3"] {
        begin_turn(&harness.root, &session, turn).await;
    }
    assert_eq!(harness.compact.requests().len(), 3);

    harness
        .root
        .emit::<SessionClosedEvent>(envelope_for::<SessionClosedEvent, _>(
            &session.clone(),
            SessionClosedPayload {
                cwd: None,
                reason: SessionCloseReason::Other,
                parent_session_id: None,
                parent_type: None,
            },
        ))
        .unwrap();
    tokio::time::sleep(Duration::from_millis(20)).await;

    begin_turn(&harness.root, &session, "t4").await;
    assert_eq!(harness.compact.requests().len(), 4);
}

#[tokio::test]
async fn closing_the_session_during_compaction_does_not_resurrect_tracking_state() {
    let harness = harness(config(), 190_000, 200_000, FakeResult::Failed).await;
    let session = SessionId::from("s");
    let (release, gate) = tokio::sync::oneshot::channel();
    *harness.compact.gate.lock().unwrap() = Some(gate);

    // 第一轮停在压缩引擎里，此时会话被关闭。
    let root = harness.root.clone();
    let closing_session = session.clone();
    let first = tokio::spawn(async move { before_turn_start(&root, &closing_session, "t1").await });
    assert!(wait_for_requests(&harness.compact, 1).await);
    harness
        .root
        .emit::<SessionClosedEvent>(envelope_for::<SessionClosedEvent, _>(
            &session.clone(),
            SessionClosedPayload {
                cwd: None,
                reason: SessionCloseReason::Other,
                parent_session_id: None,
                parent_type: None,
            },
        ))
        .unwrap();
    tokio::time::sleep(Duration::from_millis(20)).await;
    release.send(()).unwrap();
    tokio::time::timeout(Duration::from_secs(5), first)
        .await
        .unwrap()
        .unwrap();

    for turn in ["t2", "t3", "t4"] {
        begin_turn(&harness.root, &session, turn).await;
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

    // 第一轮停在压缩引擎里，同一会话又有新一轮开始。
    let root = harness.root.clone();
    let first_session = session.clone();
    let first = tokio::spawn(async move { before_turn_start(&root, &first_session, "t1").await });
    assert!(wait_for_requests(&harness.compact, 1).await);
    begin_turn(&harness.root, &session, "t2").await;

    assert_eq!(harness.compact.requests().len(), 1);
    release.send(()).unwrap();
    tokio::time::timeout(Duration::from_secs(5), first)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(harness.ended.lock().unwrap().len(), 1);
}

#[test]
fn plugin_name_is_the_contract_service_name() {
    assert_eq!(CompactAutoService::NAME, "codeagent.compact.auto");
}

/// `/context` 返回前的 waterfall：本插件把自动压缩阈值补进响应体。
#[tokio::test]
async fn context_query_response_carries_the_auto_compact_threshold() {
    let _env = support::env_lock::env_lock();
    let harness = harness(config(), 0, 200_000, FakeResult::Failed).await;
    let body = harness
        .root
        .waterfall::<ContextQueryResultEvent, _, _>(
            serde_json::json!({ "session_id": "s" }),
            |body| async move { Ok(body) },
        )
        .await
        .unwrap();
    // 阈值口径与触发方一致：有效窗口 200k 的 90%；保留缓冲是窗口与阈值之差。
    assert_eq!(body["autoCompactThreshold"], 180_000_i64);
    assert_eq!(body["autoCompactBuffer"], 20_000_i64);
    assert_eq!(body["isAutoCompactEnabled"], true);
    assert_eq!(body["compact"]["available"], true);
}

/// `compact` 对象里上下文端点先填好的字段（压缩时间）不能被订阅方覆盖掉。
#[tokio::test]
async fn context_query_keeps_the_compaction_timestamp_filled_by_the_endpoint() {
    let harness = harness(config(), 0, 200_000, FakeResult::Failed).await;
    let body = harness
        .root
        .waterfall::<ContextQueryResultEvent, _, _>(
            serde_json::json!({
                "session_id": "s",
                "compact": { "last_compacted_at": "2026-12-06T12:00:00+00:00" },
            }),
            |body| async move { Ok(body) },
        )
        .await
        .unwrap();
    assert_eq!(body["compact"]["available"], true);
    assert_eq!(
        body["compact"]["last_compacted_at"], "2026-12-06T12:00:00+00:00",
        "{body}"
    );
}

/// 自动压缩被关闭时不写入阈值：字段保持契约里的空值。
#[tokio::test]
async fn context_query_omits_the_threshold_when_auto_compact_is_disabled() {
    let config = AutoCompactConfig {
        auto_enabled: false,
        ..config()
    };
    let harness = harness(config, 0, 200_000, FakeResult::Failed).await;
    let body = harness
        .root
        .waterfall::<ContextQueryResultEvent, _, _>(
            serde_json::json!({ "session_id": "s" }),
            |body| async move { Ok(body) },
        )
        .await
        .unwrap();
    assert!(body.get("autoCompactThreshold").is_none(), "{body}");
    assert_eq!(body["isAutoCompactEnabled"], false);
    // 自动压缩关闭时保留缓冲取手动压缩的缓冲。
    assert_eq!(body["autoCompactBuffer"], 3_000_i64, "{body}");
    assert_eq!(body["compact"]["available"], false);
    assert!(body["compact"]["reason"].is_string(), "{body}");
}

/// 阈值按响应里的窗口算：上下文端点已经为会话当前模型解析出 `maxTokens`，阈值必须与它同源，
/// 不能再经模型运行时解析出另一个模型（例如默认模型）。
#[tokio::test]
async fn context_query_derives_the_threshold_from_the_response_window() {
    // 阈值口径读进程级环境变量，断言阈值的用例统一持锁串行。
    let _env = support::env_lock::env_lock();
    // 模型运行时给的窗口是 200k（与端点解析出的模型不同），响应里的窗口是 1M。
    let harness = harness(config(), 0, 200_000, FakeResult::Failed).await;
    let body = harness
        .root
        .waterfall::<ContextQueryResultEvent, _, _>(
            serde_json::json!({ "session_id": "s", "maxTokens": 1_000_000_i64 }),
            |body| async move { Ok(body) },
        )
        .await
        .unwrap();

    assert_eq!(body["autoCompactThreshold"], 900_000_i64, "{body}");
}

/// 百分比覆写在查询时重读：插件挂载后再设置环境变量，下一次查询就按覆写后的阈值报告。
#[tokio::test]
async fn context_query_follows_the_pct_override_set_after_mount() {
    let _env = support::env_lock::env_lock();
    let harness = harness(config(), 0, 200_000, FakeResult::Failed).await;
    // SAFETY: 本用例持有环境变量锁，串行改动进程级开关。
    unsafe { std::env::set_var("CODEAGENT3_AUTOCOMPACT_PCT_OVERRIDE", "50") };
    let body = harness
        .root
        .waterfall::<ContextQueryResultEvent, _, _>(
            serde_json::json!({ "session_id": "s", "maxTokens": 1_000_000_i64 }),
            |body| async move { Ok(body) },
        )
        .await
        .unwrap();
    // SAFETY: 同上；在断言前恢复，避免影响后续用例。
    unsafe { std::env::remove_var("CODEAGENT3_AUTOCOMPACT_PCT_OVERRIDE") };

    // 1M × 50% 低于 1M − 13k，取较小者。
    assert_eq!(body["autoCompactThreshold"], 500_000_i64, "{body}");
}

/// 用户设置里的 `autoCompactThrd` 优先于构建期比例：查询时读取，无需重新挂载插件。
#[tokio::test]
async fn context_query_follows_the_threshold_ratio_in_user_settings() {
    let _env = support::env_lock::env_lock();
    let (harness, _dir) = harness_with_user_settings(
        config(),
        0,
        200_000,
        FakeResult::Failed,
        200_000,
        r#"{"autoCompactThrd": 0.65}"#,
    )
    .await;
    let body = harness
        .root
        .waterfall::<ContextQueryResultEvent, _, _>(
            serde_json::json!({ "session_id": "s" }),
            |body| async move { Ok(body) },
        )
        .await
        .unwrap();

    assert_eq!(body["autoCompactThreshold"], 130_000_i64, "{body}");
    assert_eq!(body["autoCompactBuffer"], 70_000_i64, "{body}");
}

/// 触发侧同样每轮读取用户设置：`autoCompactThrd` 调低后，原本不到阈值的用量也会触发。
#[tokio::test]
async fn turn_start_follows_the_threshold_ratio_in_user_settings() {
    let _env = support::env_lock::env_lock();
    let (harness, _dir) = harness_with_user_settings(
        config(),
        135_000,
        200_000,
        FakeResult::Success,
        200_000,
        r#"{"autoCompactThrd": 0.65}"#,
    )
    .await;

    begin_turn(&harness.root, &SessionId::from("s"), "t1").await;

    // 默认比例 90% 对应 180k，135k 不会触发；按用户设置的 65%（130k）则触发。
    assert_eq!(
        harness.compact.requests().len(),
        1,
        "{:?}",
        harness.compact.requests()
    );
}

/// 用户设置关闭自动压缩后：不再触发，`/context` 也不再报告阈值。
#[tokio::test]
async fn auto_compact_disabled_in_user_settings_is_reported_and_never_triggers() {
    let _env = support::env_lock::env_lock();
    let (harness, _dir) = harness_with_user_settings(
        config(),
        190_000,
        200_000,
        FakeResult::Success,
        200_000,
        r#"{"autoCompactEnabled": false}"#,
    )
    .await;

    begin_turn(&harness.root, &SessionId::from("s"), "t1").await;
    let body = harness
        .root
        .waterfall::<ContextQueryResultEvent, _, _>(
            serde_json::json!({ "session_id": "s" }),
            |body| async move { Ok(body) },
        )
        .await
        .unwrap();

    assert!(harness.compact.requests().is_empty());
    assert_eq!(body["isAutoCompactEnabled"], false, "{body}");
    assert!(body.get("autoCompactThreshold").is_none(), "{body}");
}

/// 宿主里 session 组件先于 compact.auto 启动，两者共用同一个逻辑插件 ID 向配置目录登记设置项。
/// 配置目录按插件 ID 只保留一份登记：后启动的 compact.auto 必须能完成登记并发布服务，
/// 否则整棵配置树都会启动失败。
#[tokio::test]
async fn compact_auto_starts_after_the_real_session_component_registered_settings() {
    let dir = tempfile::tempdir().unwrap();
    let stack = support::mount::mount_stack(dir.path(), Some("{}"), None).await;
    let root = stack.runtime.context();
    mount_meter(&root, 0_u64, 200_000_u64).await;
    mount_compact(&root, FakeResult::Failed).await;
    mount_window_model(&root, 200_000_u32).await;

    root.plugin(CompactAutoPlugin, config())
        .await
        .expect("compact.auto must start after the session component registered its settings");
    stack.service::<CompactAutoService>();
}
