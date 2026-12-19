//! 压缩主流程与两个插件的接续：`pre/compact` 交付预备摘要、`compact/manual-requested` 手动
//! 压缩接管、`session-management/compact/completed` 完成通知。

mod support;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use codeagent_plugin_session_management::plugin::codeagent::compact::CompactPlugin;
use codeagent_plugin_session_management::plugin::codeagent::compact_prepare::CompactPreparePlugin;
use codeagent_plugin_session_management::plugin::codeagent::compact_reactive::CompactReactivePlugin;
use codeagent_plugin_session_management::plugin::codeagent::session_revert::SessionRevertPlugin;
use context_management_contracts::BoxFuture;
use context_management_contracts::DecisionAction;
use context_management_contracts::QuerySource;
use context_management_contracts::context::ContextApi;
use context_management_contracts::context::ContextContextApi;
use context_management_contracts::context::ContextData;
use context_management_contracts::context::ContextTokenMeterApi;
use context_management_contracts::context::ViewError;
use context_management_contracts::context::context_token_meter::{
    AttachmentEstimator, CategoryOpts, ContextWindowLimits, CountTokensError, MeterError,
    NormalizedTokenUsage, TokenCategory, TokenDetails, TokenEstimate,
};
use context_management_contracts::context::service::ContextService;
use context_management_contracts::context::service::ContextTokenMeterService;
use context_management_contracts::context::{RequestContext, RequestContextOption};
use context_management_contracts::session::Message;
use context_management_contracts::session::MessageId;
use context_management_contracts::session::MessageRevision;
use context_management_contracts::session::service::{SessionHistoryService, SessionRevertService};
use context_management_contracts::session::session_history::{
    BackupService, EffectRange, EffectRollbackReport, HistoryError, ReversibleEffect,
    SessionHistoryApi,
};
use context_management_contracts::session::session_revert::CheckpointRequest;
use context_management_contracts::session::{MessageBlock, MessageExt};
use context_management_contracts::session_management::compact::{
    CleanupReason, CompactCompletedArgs, CompactDirection, CompactEngine, CompactError,
    CompactRequest, CompactTrigger, CompactionDelta, CompactionEndReason, CompactionEnded,
    CompactionFailure, CompactionStarted, PostCompactDecision,
};
use context_management_contracts::session_management::service::compact::{
    CompactCompletedEvent, CompactPostCompactEvent, CompactService, CompactionDeltaEvent,
    CompactionEndedEvent, CompactionStartedEvent,
};
use context_management_contracts::transcript::service::TranscriptService;
use cordis_plugin_sdk::sdk::FunctionPlugin;
use cordis_plugin_sdk::{
    CallbackError, Context, Listener, ListenerOptions, PluginRunContext, ResourceError, Runtime,
    Service,
};
use core_contracts::{CancellationToken, ModelRef, SessionId};
use model_access_contracts::inference::ToolSchema;

const SESSION: &str = "s";
/// 摘要消息正文固定带有的前缀。
const COMPACT_SUMMARY_PREFIX: &str = "Compact summary\n";
const ENGINE_SUMMARY: &str = "engine summary marker a41b";
const PREPARED_SUMMARY: &str = "prepared summary marker 5d1e";
/// 上下文服务报告的当前上下文 token 数。
const CONTEXT_TOKENS: u64 = 140_000;

struct FakeContext;

impl ContextContextApi for FakeContext {
    fn get_request_context<'a>(
        &'a self,
        session_id: &'a SessionId,
        _revision: Option<MessageRevision>,
        model: ModelRef,
        query_source: QuerySource,
        _option: Option<RequestContextOption>,
    ) -> BoxFuture<'a, Result<RequestContext, ViewError>> {
        Box::pin(async move {
            Ok(RequestContext {
                session_id: session_id.clone(),
                revision: MessageRevision {
                    revision_id: "1".to_owned(),
                },
                model,
                query_source,
                system: Vec::new(),
                messages: Vec::new(),
                tools: Vec::new(),
            })
        })
    }

    fn get_usage<'a>(
        &'a self,
        _session_id: &'a SessionId,
        _revision: Option<MessageRevision>,
    ) -> BoxFuture<
        'a,
        Result<
            Option<
                context_management_contracts::context::context_token_meter::NormalizedTokenUsage,
            >,
            ViewError,
        >,
    > {
        // 压缩前 token 计数取自上一次模型调用的用量：这里报告 140000，大于预备摘要的估算值，
        // 收益性校验因此通过。
        Box::pin(async {
            Ok(Some(
                context_management_contracts::context::context_token_meter::NormalizedTokenUsage {
                    input_tokens: CONTEXT_TOKENS,
                    ..Default::default()
                },
            ))
        })
    }

    fn analyze_context<'a>(
        &'a self,
        _session_id: &'a SessionId,
        _revision: Option<MessageRevision>,
        _model: ModelRef,
    ) -> BoxFuture<'a, Result<ContextData, ViewError>> {
        Box::pin(async { unimplemented!("not used by compaction") })
    }

    fn run_context_command<'a>(
        &'a self,
        _session_id: &'a SessionId,
        _args: context_management_contracts::context::ContextCommandArgs,
        _model: ModelRef,
    ) -> BoxFuture<'a, Result<ContextData, ViewError>> {
        Box::pin(async { unimplemented!("not used by compaction") })
    }

    fn set_system_prompt<'a>(
        &'a self,
        _session_id: &'a SessionId,
        _system_prompt: Option<String>,
    ) -> BoxFuture<'a, Result<(), ViewError>> {
        Box::pin(async { unimplemented!("not used by compaction") })
    }

    fn append_system_prompt<'a>(
        &'a self,
        _session_id: &'a SessionId,
        _append_system_prompt: Option<String>,
    ) -> BoxFuture<'a, Result<(), ViewError>> {
        Box::pin(async { unimplemented!("not used by compaction") })
    }
}

impl ContextApi for FakeContext {
    fn create_session_context<'a>(
        &'a self,
        _session_id: &'a SessionId,
    ) -> BoxFuture<'a, Result<context_management_contracts::context::ContextContext, ViewError>>
    {
        Box::pin(async { unimplemented!("not used by compaction") })
    }

    fn get_session_context<'a>(
        &'a self,
        _session_id: &'a SessionId,
    ) -> BoxFuture<
        'a,
        Result<Option<context_management_contracts::context::ContextContext>, ViewError>,
    > {
        Box::pin(async { unimplemented!("not used by compaction") })
    }

    fn delete_session_context<'a>(
        &'a self,
        _session_id: &'a SessionId,
    ) -> BoxFuture<'a, Result<(), ViewError>> {
        Box::pin(async { unimplemented!("not used by compaction") })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EngineResult {
    Success,
    Failed,
    Aborted,
}

struct FakeEngine {
    calls: Arc<AtomicUsize>,
    result: EngineResult,
}

impl CompactEngine for FakeEngine {
    fn compact<'a>(
        &'a self,
        _session_id: &'a SessionId,
        _request: &RequestContext,
        _instructions: Option<String>,
        _direction: Option<CompactDirection>,
        _message_id: Option<MessageId>,
    ) -> BoxFuture<
        'a,
        Result<
            context_management_contracts::session_management::compact::CompactSummary,
            CompactError,
        >,
    > {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let result = self.result;
        Box::pin(async move {
            match result {
                EngineResult::Success => Ok(ENGINE_SUMMARY.to_owned().into()),
                EngineResult::Failed => Err(CompactError::Engine("engine failed".to_owned())),
                EngineResult::Aborted => Err(CompactError::Aborted),
            }
        })
    }
}

#[derive(Default)]
struct Events {
    started: Mutex<Vec<CompactionStarted>>,
    deltas: Mutex<Vec<CompactionDelta>>,
    ended: Mutex<Vec<CompactionEnded>>,
    completed: Mutex<Vec<CompactCompletedArgs>>,
}

struct Harness {
    _runtime: Runtime,
    root: Context,
    session: support::FakeSession,
    events: Arc<Events>,
    engine_calls: Arc<AtomicUsize>,
}

async fn harness(engine_result: EngineResult) -> Harness {
    let (runtime, root) = support::runtime();
    let session = support::FakeSession::new();
    let session_id = SessionId::from(SESSION);
    session.register(&session_id);
    session.set_messages(vec![
        support::user_message("m1", "first"),
        support::assistant_message("m2", "second"),
    ]);
    root.plugin(support::FakeSessionPlugin, Arc::new(session.clone()))
        .await
        .unwrap();
    root.plugin(
        FunctionPlugin::new(
            "test.context",
            move |run: PluginRunContext, _: Arc<()>| async move {
                run.provide(Arc::new(ContextService {
                    api: Box::new(FakeContext),
                }))?;
                Ok::<_, ResourceError>(())
            },
        ),
        (),
    )
    .await
    .unwrap();
    let events = mount_event_listeners(&root).await;
    root.plugin(codeagent_plugin_session_state::SessionStatePlugin, ()).await.unwrap();
    root.plugin(CompactPlugin, ()).await.unwrap();
    let engine_calls = Arc::new(AtomicUsize::new(0));
    let engine = FakeEngine {
        calls: Arc::clone(&engine_calls),
        result: engine_result,
    };
    root.get::<CompactService>()
        .unwrap()
        .call(|service: &CompactService, _| service.api.register_engine(Box::new(engine)))
        .unwrap()
        .unwrap();
    Harness {
        _runtime: runtime,
        root,
        session,
        events,
        engine_calls,
    }
}

async fn mount_event_listeners(root: &Context) -> Arc<Events> {
    let events = Arc::new(Events::default());
    let started = Arc::clone(&events);
    root.plugin(
        FunctionPlugin::new("test.events", move |run: PluginRunContext, _: Arc<()>| {
            let started = Arc::clone(&started);
            async move {
                run.on(
                    Listener::<CompactionStartedEvent>::observer(move |_, args| {
                        started.started.lock().unwrap().push(args.properties);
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
    let deltas = Arc::clone(&events);
    root.plugin(
        FunctionPlugin::new(
            "test.events.delta",
            move |run: PluginRunContext, _: Arc<()>| {
                let deltas = Arc::clone(&deltas);
                async move {
                    run.on(Listener::<CompactionDeltaEvent>::observer(move |_, args| {
                        deltas.deltas.lock().unwrap().push(args.properties);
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
    let ended = Arc::clone(&events);
    root.plugin(
        FunctionPlugin::new(
            "test.events.ended",
            move |run: PluginRunContext, _: Arc<()>| {
                let ended = Arc::clone(&ended);
                async move {
                    run.on(Listener::<CompactionEndedEvent>::observer(move |_, args| {
                        ended.ended.lock().unwrap().push(args.properties);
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
    let completed = Arc::clone(&events);
    root.plugin(
        FunctionPlugin::new(
            "test.events.completed",
            move |run: PluginRunContext, _: Arc<()>| {
                let completed = Arc::clone(&completed);
                async move {
                    run.on(Listener::<CompactCompletedEvent>::observer(move |_, args| {
                        completed.completed.lock().unwrap().push(args.properties);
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
    events
}

fn compact_request(trigger: CompactTrigger, instructions: Option<&str>) -> CompactRequest {
    CompactRequest {
        operation_id: "op".to_owned(),
        trigger,
        custom_instructions: instructions.map(str::to_owned),
        message_id: None,
        direction: None,
        model: support::model_ref("model-a"),
        deadline: Instant::now() + Duration::from_secs(30),
        cancellation: CancellationToken::new(),
    }
}

async fn request(
    root: &Context,
    trigger: CompactTrigger,
    instructions: Option<&str>,
) -> Result<
    context_management_contracts::session_management::compact::CompactionCommitted,
    CompactionFailure,
> {
    let session_id = SessionId::from(SESSION);
    let request = compact_request(trigger, instructions);
    root.get::<CompactService>()
        .unwrap()
        .call_async(move |service, _| async move {
            service.api.request_compaction(&session_id, request).await
        })
        .await
        .unwrap()
}

fn summary_texts(session: &support::FakeSession) -> Vec<String> {
    session
        .messages_snapshot()
        .into_iter()
        .filter_map(|message| {
            let MessageBlock::Text { text } = message.blocks().first()? else {
                return None;
            };
            Some(
                text.strip_prefix(COMPACT_SUMMARY_PREFIX)
                    .unwrap_or(text)
                    .to_owned(),
            )
        })
        .collect()
}

/// SDV for 压缩完成通知：成功与失败各发布一条，原因不同。
///
/// # Brief
/// 以成功的引擎调用一次自动压缩，再以失败的引擎调用一次，断言每次都收到 1 条
/// `session-management/compact/completed`，成功时原因为 `CompactCompleted`，失败时为 `ErrorRecovery`。
#[tokio::test]
async fn compaction_completed_is_published_on_success_and_failure() {
    let success = harness(EngineResult::Success).await;
    request(&success.root, CompactTrigger::Auto, None)
        .await
        .unwrap();
    let failure = harness(EngineResult::Failed).await;
    let failed = request(&failure.root, CompactTrigger::Auto, None).await;

    assert!(failed.is_err());
    assert_eq!(success.events.completed.lock().unwrap().len(), 1);
    assert_eq!(
        success.events.completed.lock().unwrap()[0].reason,
        CleanupReason::CompactCompleted
    );
    assert_eq!(failure.events.completed.lock().unwrap().len(), 1);
    assert_eq!(
        failure.events.completed.lock().unwrap()[0].reason,
        CleanupReason::ErrorRecovery
    );
}

/// SDV for 预备摘要交付：带自定义指令的压缩不使用预备摘要。
///
/// # Brief
/// 主流程与预备插件挂载，预备摘要已就绪；以触发来源为手动、自定义指令非空调用压缩，
/// 断言压缩引擎被调用 1 次，且提交的摘要不是预备摘要。
#[tokio::test]
async fn manual_compaction_with_instructions_skips_prepared_summary() {
    let _env = support::env_lock::env_lock();
    set_prepare_switch(true);
    let harness = prepared_harness().await;
    turn_start(&harness.root, "t1");
    tokio::time::sleep(Duration::from_millis(60)).await;
    // 预备生成已让引擎跑过 1 次；下面的压缩若使用预备摘要，引擎不会再被调用。
    let before = harness.engine_calls.load(Ordering::SeqCst);

    request(&harness.root, CompactTrigger::Manual, Some("聚焦接口"))
        .await
        .unwrap();

    assert_eq!(harness.engine_calls.load(Ordering::SeqCst), before + 1);
    let committed = summary_texts(&harness.session);
    assert!(
        !committed.iter().any(|text| *text == PREPARED_SUMMARY),
        "the prepared summary must not be used: {committed:?}"
    );
}

/// 只报告固定 token 数的计量服务替身，其余能力不支持。
#[derive(Clone, Copy)]
struct FixedMeter(u64);

impl ContextTokenMeterApi for FixedMeter {
    fn get_token(
        &self,
        _session_id: &SessionId,
        messages: &[Message],
        _tools: &[ToolSchema],
        _model: &ModelRef,
        _input_only: bool,
    ) -> Result<u64, MeterError> {
        // 不含压缩边界的列表报告配置的固定 token 数；含压缩边界的列表是预备插件收益性校验的
        // 「压缩后」消息列表（边界、摘要、锚点之后的消息），按正文字符数估算，使它的 token 数
        // 小于当前上下文。
        if !messages
            .iter()
            .any(|message| matches!(message, Message::CompactBoundary(_)))
        {
            return Ok(self.0);
        }
        let chars: usize = messages
            .iter()
            .filter_map(|message| match message.blocks().first() {
                Some(MessageBlock::Text { text }) => Some(text.chars().count()),
                _ => None,
            })
            .sum();
        Ok((chars as u64).div_ceil(4))
    }

    fn get_effective_context_window_size(
        &self,
        _session_id: &SessionId,
        _model: &ModelRef,
    ) -> Result<ContextWindowLimits, MeterError> {
        Ok(ContextWindowLimits {
            context_window: 200_000,
            max_input: 200_000,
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

/// 主流程与预备插件同时挂载，预备摘要已就绪。
async fn prepared_harness() -> Harness {
    let harness = harness(EngineResult::Success).await;
    mount_meter(&harness.root, 140_000).await;
    support::window_model::mount_window_model(&harness.root, 200_000).await;
    harness.root.plugin(CompactPreparePlugin, ()).await.unwrap();
    harness
}

async fn mount_meter(root: &Context, tokens: u64) {
    let published = FixedMeter(tokens);
    root.plugin(
        FunctionPlugin::new(
            "test.meter",
            move |run: PluginRunContext, _: Arc<()>| async move {
                run.provide(Arc::new(ContextTokenMeterService {
                    api: Box::new(published),
                }))?;
                Ok::<_, ResourceError>(())
            },
        ),
        (),
    )
    .await
    .unwrap();
}

fn turn_start(root: &Context, turn: &str) {
    let notification =
        agent_runtime_contracts::services::execution_and_scheduling::LoopStageNotification {
            session_id: SessionId::from(SESSION),
            run_id: agent_runtime_contracts::execution_and_scheduling::RunId::new("r"),
            turn_id: Some(core_contracts::TurnId::new(turn)),
            stage:
                agent_runtime_contracts::services::execution_and_scheduling::LoopStage::TurnStart,
        };
    root.emit::<agent_runtime_contracts::services::execution_and_scheduling::events::LoopStageEvent>(
        support::agent_runtime_events::stage_event(notification),
    )
    .unwrap();
}

/// 持锁期间改写环境变量；调用方须持有 `support::env_lock`。
fn set_prepare_switch(enabled: bool) {
    // SAFETY: 调用方持有环境变量锁，串行改动进程级开关。
    unsafe {
        std::env::remove_var("DISABLE_PREPARED_COMPACTION");
        if enabled {
            std::env::set_var("CODEAGENT3_PREPARED_COMPACTION", "1");
        } else {
            std::env::remove_var("CODEAGENT3_PREPARED_COMPACTION");
        }
    }
}

/// SDV for 预备摘要命中：自动压缩直接使用预备摘要，不调用压缩引擎。
///
/// # Brief
/// 主流程与预备插件同时挂载，轮次开始后预备摘要就绪；以触发来源为自动调用压缩，
/// 断言引擎只被预备生成调用 1 次、提交的消息里有预备摘要正文。
#[tokio::test]
async fn compact_triggered_uses_prepared_summary_and_skips_the_engine() {
    let _env = support::env_lock::env_lock();
    set_prepare_switch(true);
    let harness = prepared_harness().await;

    turn_start(&harness.root, "t1");
    tokio::time::sleep(Duration::from_millis(60)).await;
    request(&harness.root, CompactTrigger::Auto, None)
        .await
        .unwrap();

    // 引擎只为后台预生成跑了一次；压缩本身没有再调用引擎。
    assert_eq!(harness.engine_calls.load(Ordering::SeqCst), 1);
    assert!(summary_texts(&harness.session).contains(&ENGINE_SUMMARY.to_owned()));
}

/// SDV for 操作标识对齐：自动压缩命中预备摘要时，边界、摘要消息与回执都用请求的操作标识。
///
/// # Brief
/// 主流程与预备插件同时挂载，轮次开始后预备摘要就绪；以触发来源为自动、操作标识
/// `op-request` 调用压缩，断言会话中边界消息标识为 `compact-boundary-op-request`、摘要消息
/// 标识为 `compact-summary-op-request`，回执的操作标识等于 `op-request`，提交的是预备摘要。
#[tokio::test]
async fn prepared_summary_hit_uses_the_request_operation_id_for_messages_and_receipt() {
    let _env = support::env_lock::env_lock();
    set_prepare_switch(true);
    let harness = prepared_harness().await;
    turn_start(&harness.root, "t1");
    tokio::time::sleep(Duration::from_millis(60)).await;
    let session_id = SessionId::from(SESSION);
    let request = CompactRequest {
        operation_id: "op-request".to_owned(),
        ..compact_request(CompactTrigger::Auto, None)
    };
    let committed = harness
        .root
        .get::<CompactService>()
        .unwrap()
        .call_async(move |service, _| async move {
            service.api.request_compaction(&session_id, request).await
        })
        .await
        .unwrap()
        .expect("the prepared summary must be committed");

    assert_eq!(committed.operation_id, "op-request");
    assert_eq!(harness.engine_calls.load(Ordering::SeqCst), 1);
    let messages = harness.session.messages_snapshot();
    let ids: Vec<&str> = messages
        .iter()
        .map(|message| message.head().id.0.as_str())
        .collect();
    assert!(
        ids.contains(&"compact-boundary-op-request"),
        "the boundary message must carry the request operation id: {ids:?}"
    );
    assert_eq!(
        ids.iter()
            .filter(|id| **id == "compact-summary-op-request")
            .count(),
        1,
        "exactly one summary message is written: {ids:?}"
    );
    // 命中的是预备摘要：引擎只在后台预生成时被调用过 1 次。
    assert_eq!(harness.engine_calls.load(Ordering::SeqCst), 1);
}

/// 只记录目标以 `codeagent_compact` 开头的日志行；正文取 `message` 字段。
#[derive(Clone, Default)]
struct MainFlowLogs {
    lines: Arc<Mutex<Vec<String>>>,
}

impl tracing::Subscriber for MainFlowLogs {
    fn enabled(&self, metadata: &tracing::Metadata<'_>) -> bool {
        metadata.target().starts_with("codeagent_compact")
    }

    fn new_span(&self, _attributes: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(1)
    }

    fn record(&self, _span: &tracing::span::Id, _values: &tracing::span::Record<'_>) {}

    fn record_follows_from(&self, _span: &tracing::span::Id, _follows: &tracing::span::Id) {}

    fn event(&self, event: &tracing::Event<'_>) {
        if !self.enabled(event.metadata()) {
            return;
        }
        let mut fields = MainFlowFields {
            text: format!("{} ", event.metadata().target()),
        };
        event.record(&mut fields);
        self.lines.lock().unwrap().push(fields.text);
    }

    fn enter(&self, _span: &tracing::span::Id) {}

    fn exit(&self, _span: &tracing::span::Id) {}
}

struct MainFlowFields {
    text: String,
}

impl tracing::field::Visit for MainFlowFields {
    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        if matches!(field.name(), "message" | "error_kind") {
            self.text.push_str(&format!("{value:?} "));
        }
    }
}

/// SDV for 日志脱敏：压缩主流程的失败日志只记错误种类，不含错误正文。
///
/// # Brief
/// 主流程挂载，压缩引擎返回带标记文本的失败，以触发来源为手动调用压缩，采集目标为压缩主
/// 流程的日志行，断言有一行 `compaction_failed` 且带错误种类 `engine`，所有日志行都不包含
/// 该标记文本。
#[tokio::test]
async fn compaction_failure_log_records_only_the_error_kind() {
    let _env = support::env_lock::env_lock();
    let error_marker = "SECRET-ENGINE-ERROR-MARKER-4b2c";
    let (runtime, root) = support::runtime();
    let session = support::FakeSession::new();
    let session_id = SessionId::from(SESSION);
    session.register(&session_id);
    session.set_messages(vec![
        support::user_message("m1", "first"),
        support::assistant_message("m2", "second"),
    ]);
    root.plugin(support::FakeSessionPlugin, Arc::new(session.clone()))
        .await
        .unwrap();
    root.plugin(
        FunctionPlugin::new(
            "test.context",
            move |run: PluginRunContext, _: Arc<()>| async move {
                run.provide(Arc::new(ContextService {
                    api: Box::new(FakeContext),
                }))?;
                Ok::<_, ResourceError>(())
            },
        ),
        (),
    )
    .await
    .unwrap();
    root.plugin(codeagent_plugin_session_state::SessionStatePlugin, ()).await.unwrap();
    root.plugin(CompactPlugin, ()).await.unwrap();
    root.get::<CompactService>()
        .unwrap()
        .call({
            move |service: &CompactService, _| {
                service.api.register_engine(Box::new(FailingEngine {
                    message: error_marker.to_owned(),
                }))
            }
        })
        .unwrap()
        .unwrap();
    let captured: Arc<Mutex<Vec<String>>> = Arc::default();
    // 日志经 Cordis 的执行器线程发出，线程局部的订阅器收不到；本套件只有这一个用例采集
    // 压缩主流程的日志，装成进程级全局订阅器。
    let _ = tracing::subscriber::set_global_default(MainFlowLogs {
        lines: Arc::clone(&captured),
    });

    let outcome = request(&root, CompactTrigger::Manual, None).await;
    drop(root);
    drop(runtime);
    assert!(outcome.is_err(), "{outcome:?}");

    let lines = captured.lock().unwrap().clone();
    let failures: Vec<&String> = lines
        .iter()
        .filter(|line| line.contains("compaction_failed"))
        .collect();
    assert_eq!(failures.len(), 1, "one failure log per failure: {lines:?}");
    assert!(
        failures[0].contains("engine"),
        "the failure log must record the error kind: {failures:?}"
    );
    assert!(
        lines.iter().all(|line| !line.contains(error_marker)),
        "the engine error text must not reach the logs: {lines:?}"
    );
}

/// 一律返回失败的压缩引擎：错误正文带调用方给的标记文本。
struct FailingEngine {
    message: String,
}

impl CompactEngine for FailingEngine {
    fn compact<'a>(
        &'a self,
        _session_id: &'a SessionId,
        _request: &RequestContext,
        _instructions: Option<String>,
        _direction: Option<CompactDirection>,
        _message_id: Option<MessageId>,
    ) -> BoxFuture<
        'a,
        Result<
            context_management_contracts::session_management::compact::CompactSummary,
            CompactError,
        >,
    > {
        let message = self.message.clone();
        Box::pin(async move { Err(CompactError::Engine(message)) })
    }
}

/// SDV for 预备摘要命中：锚点之后追加消息不使预备摘要失效。
///
/// # Brief
/// 预生成后会话在锚点之后追加 1 条消息，再以触发来源为自动调用压缩，断言引擎仍只被预备
/// 生成调用过 1 次（压缩本身使用了预备摘要）。
#[tokio::test]
async fn compact_triggered_uses_prepared_summary_when_messages_follow_the_anchor() {
    let _env = support::env_lock::env_lock();
    set_prepare_switch(true);
    let harness = prepared_harness().await;
    turn_start(&harness.root, "t1");
    tokio::time::sleep(Duration::from_millis(60)).await;
    let mut appended = harness.session.messages_snapshot();
    appended.push(support::user_message("m3", "appended"));
    harness.session.set_messages(appended);

    request(&harness.root, CompactTrigger::Auto, None)
        .await
        .unwrap();

    assert_eq!(harness.engine_calls.load(Ordering::SeqCst), 1);
}

/// SDV for 预备摘要未命中：锚点之前的消息变化后回退到压缩引擎。
///
/// # Brief
/// 预生成后在锚点之前插入 1 条消息，再以触发来源为自动调用压缩，断言压缩引擎被多调用 1 次。
#[tokio::test]
async fn compact_triggered_falls_back_to_engine_when_prefix_changed() {
    let _env = support::env_lock::env_lock();
    set_prepare_switch(true);
    let harness = prepared_harness().await;
    turn_start(&harness.root, "t1");
    tokio::time::sleep(Duration::from_millis(60)).await;
    let mut changed = harness.session.messages_snapshot();
    changed.insert(1, support::user_message("m3", "inserted before the anchor"));
    harness.session.set_messages(changed);

    request(&harness.root, CompactTrigger::Auto, None)
        .await
        .unwrap();

    assert_eq!(harness.engine_calls.load(Ordering::SeqCst), 2);
}

/// SDV for 仅响应式模式：主流程发布手动压缩 hook，并提交被接管的压缩结果。
///
/// # Brief
/// 主流程与响应式插件挂载，`CODEAGENT_FORCE_REACTIVE_ONLY` 设为 `1`，以触发来源为手动调用
/// 压缩，断言提交成功；手动触发的 `started`、`delta`、`ended` 各 0 条；提交之后触发来源为
/// 响应式的 `delta` 与 `ended` 各 1 条，操作标识与 `started` 相同。
#[tokio::test]
async fn manual_request_publishes_hook_and_commits_taken_over_result() {
    let _env = support::env_lock::env_lock();
    let harness = takeover_harness(EngineResult::Success).await;

    let committed = request(&harness.root, CompactTrigger::Manual, None).await;
    // SAFETY: 本用例持有环境变量锁，串行改动进程级开关；在断言前恢复，避免影响后续用例。
    unsafe { std::env::remove_var("CODEAGENT_FORCE_REACTIVE_ONLY") };

    let committed =
        committed.expect("the taken-over compaction must be committed by the main flow");
    let started = harness.events.started.lock().unwrap();
    let manual = started
        .iter()
        .filter(|event| event.trigger == CompactTrigger::Manual)
        .count();
    assert_eq!(started.len(), 1);
    assert_eq!(started[0].trigger, CompactTrigger::Reactive);
    assert_eq!(manual, 0);
    // 回执的操作标识与响应式插件的 `started` 相同：客户端靠它把成功事件与开始事件对上。
    assert_eq!(committed.operation_id, started[0].operation_id);
    // 摘要仍由响应式路径经压缩引擎生成：引擎恰好被调用 1 次，主流程只负责提交。
    assert_eq!(harness.engine_calls.load(Ordering::SeqCst), 1);
    let deltas = harness.events.deltas.lock().unwrap();
    let ended = harness.events.ended.lock().unwrap();
    assert_eq!(deltas.len(), 1);
    assert_eq!(deltas[0].operation_id, started[0].operation_id);
    assert_eq!(ended.len(), 1);
    assert_eq!(ended[0].trigger, CompactTrigger::Reactive);
    assert_eq!(ended[0].operation_id, started[0].operation_id);
    assert!(ended[0].error.is_none());
    assert!(
        ended
            .iter()
            .all(|event| event.trigger != CompactTrigger::Manual)
    );
}

/// 主流程与响应式插件同时挂载，并打开仅响应式模式。
///
/// 调用方须持有环境变量锁，并在断言前自行恢复 `CODEAGENT_FORCE_REACTIVE_ONLY`。
async fn takeover_harness(engine_result: EngineResult) -> Harness {
    let harness = harness(engine_result).await;
    support::window_model::mount_window_model(&harness.root, 200_000).await;
    harness
        .root
        .plugin(CompactReactivePlugin, ())
        .await
        .unwrap();
    // SAFETY: 调用方持有环境变量锁，串行改动进程级开关。
    unsafe { std::env::set_var("CODEAGENT_FORCE_REACTIVE_ONLY", "1") };
    harness
}

/// SDV for 仅响应式模式：接管后生成失败时，手动压缩以失败结束且不回退。
///
/// # Brief
/// 仅响应式模式开启，摘要生成返回失败，以触发来源为手动调用压缩，断言返回失败、压缩引擎
/// 只被响应式路径调用 1 次、会话消息未被替换、触发来源为手动的 `started` 与 `ended` 各 0 条。
#[tokio::test]
async fn manual_compaction_fails_when_takeover_fails() {
    let _env = support::env_lock::env_lock();
    let harness = takeover_harness(EngineResult::Failed).await;

    let outcome = request(&harness.root, CompactTrigger::Manual, None).await;
    // SAFETY: 本用例持有环境变量锁；在断言前恢复，避免影响后续用例。
    unsafe { std::env::remove_var("CODEAGENT_FORCE_REACTIVE_ONLY") };

    assert!(
        matches!(outcome, Err(CompactionFailure::Failed { .. })),
        "{outcome:?}"
    );
    // 引擎只被响应式路径调用过一次（生成失败）；主流程没有回退到默认路径再压一次。
    assert_eq!(harness.engine_calls.load(Ordering::SeqCst), 1);
    // 会话消息未被替换：仍是原来的 2 条，没有压缩边界，也没有摘要。
    // `summary_texts` 会收集全部文本消息，这里按摘要前缀判定是否存在摘要消息。
    let messages = harness.session.messages_snapshot();
    assert_eq!(messages.len(), 2);
    assert!(
        messages
            .iter()
            .all(|message| !matches!(message, Message::CompactBoundary(_)))
    );
    assert!(messages.iter().all(|message| {
        !matches!(message.blocks().first(), Some(MessageBlock::Text { text }) if text.starts_with(COMPACT_SUMMARY_PREFIX))
    }));
    // 过程事件只由响应式路径发布：`started` 1 条、带错误的 `ended` 1 条，触发来源都是响应式；
    // 主流程不再补发手动触发的 `started` 与 `ended`，错误正文不出现在事件里。
    let started = harness.events.started.lock().unwrap();
    let ended = harness.events.ended.lock().unwrap();
    assert_eq!(started.len(), 1);
    assert_eq!(started[0].trigger, CompactTrigger::Reactive);
    assert_eq!(ended.len(), 1);
    assert_eq!(ended[0].trigger, CompactTrigger::Reactive);
    assert_eq!(ended[0].operation_id, started[0].operation_id);
    assert!(ended[0].error.is_some());
    assert!(harness.events.deltas.lock().unwrap().is_empty());
    assert!(
        ended.iter().all(|event| !event
            .error
            .as_deref()
            .unwrap_or_default()
            .contains("engine failed")),
        "the engine error text must not reach the events: {ended:?}"
    );
}

/// SDV for 仅响应式模式：接管后生成被中止时，手动压缩以中止结束且不回退。
///
/// # Brief
/// 仅响应式模式开启，摘要生成返回中止，以触发来源为手动调用压缩，断言返回中止、压缩引擎
/// 只被响应式路径调用 1 次、会话消息未被替换、`ended` 1 条且原因为 `Aborted`、不带错误信息。
#[tokio::test]
async fn manual_compaction_aborts_when_takeover_aborts() {
    let _env = support::env_lock::env_lock();
    let harness = takeover_harness(EngineResult::Aborted).await;

    let outcome = request(&harness.root, CompactTrigger::Manual, None).await;
    // SAFETY: 本用例持有环境变量锁；在断言前恢复，避免影响后续用例。
    unsafe { std::env::remove_var("CODEAGENT_FORCE_REACTIVE_ONLY") };

    assert!(
        matches!(outcome, Err(CompactionFailure::Aborted { .. })),
        "{outcome:?}"
    );
    // 主流程没有回退到默认路径：引擎只在响应式路径里被调用过（并被中止）。
    assert_eq!(harness.engine_calls.load(Ordering::SeqCst), 1);
    assert_eq!(harness.session.messages_snapshot().len(), 2);
    let ended = harness.events.ended.lock().unwrap();
    assert_eq!(ended.len(), 1);
    assert_eq!(ended[0].trigger, CompactTrigger::Reactive);
    assert_eq!(ended[0].reason, CompactionEndReason::Aborted);
    assert_eq!(ended[0].error, None);
    assert_eq!(harness.events.started.lock().unwrap().len(), 1);
    assert!(harness.events.deltas.lock().unwrap().is_empty());
}

/// SDV for 事件成对：被接管的手动压缩提交失败时，主流程补发一条带错误的 `ended`。
///
/// # Brief
/// 仅响应式模式开启，会话回退插件、响应式插件与压缩主流程同时挂载，会话提交返回修订冲突；
/// 以触发来源为手动调用压缩，断言返回失败，触发来源为响应式的 `started` 与 `ended` 各 1 条
/// 且操作标识相同，`ended` 带错误信息，`delta` 0 条；此后非用户消息的检查点不再被跳过。
#[tokio::test]
async fn taken_over_compaction_publishes_ended_when_commit_fails() {
    let _env = support::env_lock::env_lock();
    let harness = takeover_harness(EngineResult::Success).await;
    let checkpoints = mount_session_revert(&harness.root).await;
    harness.session.fail_commits_with_revision_conflict();

    let outcome = request(&harness.root, CompactTrigger::Manual, None).await;
    // SAFETY: 本用例持有环境变量锁；在断言前恢复，避免影响后续用例。
    unsafe { std::env::remove_var("CODEAGENT_FORCE_REACTIVE_ONLY") };

    assert!(
        matches!(outcome, Err(CompactionFailure::Failed { .. })),
        "{outcome:?}"
    );
    // 会话消息未被替换：提交每次都因修订冲突被拒绝。
    assert_eq!(harness.session.messages_snapshot().len(), 2);
    // 事件断言放在块内：std 锁的 guard 不跨越后面的 `.await`。
    {
        let started = harness.events.started.lock().unwrap();
        let ended = harness.events.ended.lock().unwrap();
        let reactive_started: Vec<&CompactionStarted> = started
            .iter()
            .filter(|event| event.trigger == CompactTrigger::Reactive)
            .collect();
        let reactive_ended: Vec<&CompactionEnded> = ended
            .iter()
            .filter(|event| event.trigger == CompactTrigger::Reactive)
            .collect();
        assert_eq!(reactive_started.len(), 1, "{started:?}");
        assert_eq!(reactive_ended.len(), 1, "{ended:?}");
        assert_eq!(
            reactive_ended[0].operation_id,
            reactive_started[0].operation_id
        );
        assert!(
            reactive_ended[0].error.is_some(),
            "the ended event must carry an error: {:?}",
            reactive_ended[0]
        );
        assert!(harness.events.deltas.lock().unwrap().is_empty());
    }
    // `started` 置位的「压缩进行中」标记已被补发的 `ended` 复位：非用户消息的检查点重新被转发。
    let before = checkpoints.load(Ordering::SeqCst);
    record_non_user_checkpoint(&harness.root).await;
    assert_eq!(checkpoints.load(Ordering::SeqCst), before + 1);
}

/// SDV for 仅响应式模式：被接管的结果在提交前被丢弃时，不发布成功事件。
///
/// # Brief
/// 仅响应式模式开启，`post/compact` 的订阅方返回 `Abort`，以触发来源为手动调用压缩，断言
/// 返回中止，触发来源为响应式的 `delta` 0 条、成功的 `ended` 0 条，且有一条与 `started`
/// 操作标识相同、原因为 `Aborted` 的 `ended`。
#[tokio::test]
async fn no_success_events_when_taken_over_result_is_rejected_before_commit() {
    let _env = support::env_lock::env_lock();
    let harness = takeover_harness(EngineResult::Success).await;
    mount_post_abort(&harness.root).await;

    let outcome = request(&harness.root, CompactTrigger::Manual, None).await;
    // SAFETY: 本用例持有环境变量锁；在断言前恢复，避免影响后续用例。
    unsafe { std::env::remove_var("CODEAGENT_FORCE_REACTIVE_ONLY") };

    assert!(
        matches!(outcome, Err(CompactionFailure::Aborted { .. })),
        "{outcome:?}"
    );
    assert!(harness.events.deltas.lock().unwrap().is_empty());
    let started = harness.events.started.lock().unwrap();
    let ended = harness.events.ended.lock().unwrap();
    assert_eq!(started.len(), 1, "{started:?}");
    // 结束事件恰好一条，且不是成功事件：原因为 `Aborted`、不带摘要正文。
    assert_eq!(ended.len(), 1, "{ended:?}");
    assert_eq!(ended[0].trigger, CompactTrigger::Reactive);
    assert_eq!(ended[0].reason, CompactionEndReason::Aborted);
    assert_eq!(ended[0].summary_text, None);
    assert_eq!(ended[0].operation_id, started[0].operation_id);
}

/// 只记录 `record_checkpoint` 调用次数的会话历史替身：会话回退插件在「压缩进行中」时跳过
/// 非用户消息的检查点，不会走到这里。
#[derive(Clone, Default)]
struct CheckpointCounter {
    recorded: Arc<AtomicUsize>,
}

impl SessionHistoryApi for CheckpointCounter {
    fn record_effect<'a>(
        &'a self,
        _session_id: &'a SessionId,
        _message_id: MessageId,
        _effect: ReversibleEffect,
    ) -> BoxFuture<'a, Result<(), HistoryError>> {
        Box::pin(async { Ok(()) })
    }

    fn register_backup_service(
        &self,
        _service: Box<dyn BackupService>,
    ) -> Result<(), HistoryError> {
        Ok(())
    }

    fn get_effects(
        &self,
        _session_id: &SessionId,
        _range: EffectRange,
    ) -> Result<Vec<ReversibleEffect>, HistoryError> {
        Ok(Vec::new())
    }

    fn revert_effects<'a>(
        &'a self,
        _session_id: &'a SessionId,
        _from: MessageId,
        _to: Option<MessageId>,
    ) -> BoxFuture<'a, Result<EffectRollbackReport, HistoryError>> {
        Box::pin(async { Err(HistoryError::Io("not used by compaction".to_owned())) })
    }

    fn record_checkpoint<'a>(
        &'a self,
        _session_id: &'a SessionId,
        _message_id: MessageId,
        _reason: &'a str,
        _label: Option<&'a str>,
        _cut_message_id: Option<MessageId>,
        _step_id: Option<&'a str>,
    ) -> BoxFuture<'a, Result<(), HistoryError>> {
        self.recorded.fetch_add(1, Ordering::SeqCst);
        Box::pin(async { Ok(()) })
    }
}

/// 挂载会话回退插件及其必需的会话历史、转录服务，返回检查点计数器。
///
/// 该插件以 `compaction/started` 置位、以 `compaction/ended` 复位「压缩进行中」标记，置位期间
/// 跳过非用户消息的检查点。
async fn mount_session_revert(root: &Context) -> Arc<AtomicUsize> {
    let recorded = Arc::new(AtomicUsize::new(0));
    let captured = CheckpointCounter {
        recorded: Arc::clone(&recorded),
    };
    root.plugin(
        FunctionPlugin::new(
            SessionHistoryService::NAME,
            move |run: PluginRunContext, _: Arc<()>| {
                let captured = captured.clone();
                async move {
                    run.provide(Arc::new(SessionHistoryService {
                        api: Box::new(captured),
                    }))?;
                    Ok::<_, ResourceError>(())
                }
            },
        ),
        (),
    )
    .await
    .unwrap();
    let transcript = support::transcript_service(&support::InMemoryBackend::new());
    root.plugin(
        FunctionPlugin::new(
            TranscriptService::NAME,
            move |run: PluginRunContext, _: Arc<()>| {
                let transcript = Arc::clone(&transcript);
                async move {
                    run.provide(transcript)?;
                    Ok::<_, ResourceError>(())
                }
            },
        ),
        (),
    )
    .await
    .unwrap();
    root.plugin(SessionRevertPlugin, ()).await.unwrap();
    recorded
}

/// 经会话回退服务记录一次非用户消息的检查点。
async fn record_non_user_checkpoint(root: &Context) {
    let request = CheckpointRequest {
        session_id: SessionId::from(SESSION),
        message_id: MessageId("m2".to_owned()),
        reason: "stop".to_owned(),
        label: None,
        cut_message_id: None,
        step_id: None,
    };
    root.get::<SessionRevertService>()
        .unwrap()
        .call_async(move |service, _| async move { service.api.checkpoint(request).await })
        .await
        .unwrap()
        .unwrap();
}

/// 挂一个 `post/compact` 订阅方：一律返回 `Abort`，使候选结果在提交前被丢弃。
async fn mount_post_abort(root: &Context) {
    root.plugin(
        FunctionPlugin::new(
            "test.post-compact-abort",
            move |run: PluginRunContext, _: Arc<()>| async move {
                run.on(
                    Listener::<CompactPostCompactEvent>::around(|_, _payload, _next| {
                        Box::pin(async move {
                            Ok::<_, CallbackError>(PostCompactDecision {
                                action: DecisionAction::Abort,
                                result_override: None,
                                autocontinue_enabled: true,
                            })
                        })
                    })
                    .options(ListenerOptions::global()),
                )?;
                Ok::<_, ResourceError>(())
            },
        ),
        (),
    )
    .await
    .unwrap();
}

/// SDV for 仅响应式模式：定向压缩不被响应式路径接管。
///
/// # Brief
/// 仅响应式模式开启，以触发来源为手动、`message_id` 指向某条消息调用压缩，断言压缩引擎被
/// 主流程调用 1 次（走默认路径），且会话里写入的是引擎摘要。
#[tokio::test]
async fn directed_manual_compaction_is_not_taken_over() {
    let _env = support::env_lock::env_lock();
    let harness = takeover_harness(EngineResult::Success).await;
    let mut request = compact_request(CompactTrigger::Manual, None);
    request.message_id = Some(MessageId("m2".to_owned()));
    request.direction = Some(CompactDirection::UpTo);

    let session_id = SessionId::from(SESSION);
    let committed = harness
        .root
        .get::<CompactService>()
        .unwrap()
        .call_async(move |service, _| async move {
            service.api.request_compaction(&session_id, request).await
        })
        .await
        .unwrap();
    // SAFETY: 本用例持有环境变量锁；在断言前恢复，避免影响后续用例。
    unsafe { std::env::remove_var("CODEAGENT_FORCE_REACTIVE_ONLY") };

    assert!(committed.is_ok(), "{committed:?}");
    // 主流程没有为定向压缩发布手动压缩 hook：引擎只被默认路径调用 1 次。
    assert_eq!(harness.engine_calls.load(Ordering::SeqCst), 1);
    let texts = summary_texts(&harness.session);
    assert!(
        texts.iter().any(|text| text == ENGINE_SUMMARY),
        "the engine summary must be committed: {texts:?}"
    );
    // 定向压缩走默认路径，过程事件由主流程按手动触发发布。
    let started = harness.events.started.lock().unwrap();
    assert_eq!(started.len(), 1);
    assert_eq!(started[0].trigger, CompactTrigger::Manual);
}
