//! compact-prepare 的 Cordis 适配：轮次开始后后台预生成摘要、压缩触发时交付、压缩完成后失效。
//!
//! 本文件是共享夹具与预备插件基本行为的入口；进程级配置项、作用域生命周期、挂载条件、
//! 与自动压缩的接续、`pre/compact` 校验链的补充用例分别在同名目录的子模块里。

mod support;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use agent_runtime_contracts::execution_and_scheduling::RunId;
use agent_runtime_contracts::services::execution_and_scheduling::events::LoopStageEvent;
use agent_runtime_contracts::services::execution_and_scheduling::{
    LoopStage, LoopStageNotification,
};
use codeagent_plugin_session_management::codeagent::event_envelope::envelope_for;
use codeagent_plugin_session_management::plugin::codeagent::compact::CompactPlugin;
use codeagent_plugin_session_management::plugin::codeagent::compact_prepare::CompactPreparePlugin;
use context_management_contracts::BoxFuture;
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
use context_management_contracts::context::service::{ContextService, ContextTokenMeterService};
use context_management_contracts::context::{RequestContext, RequestContextOption};
use context_management_contracts::session::Message;
use context_management_contracts::session::service::SessionClosedEvent;
use context_management_contracts::session::{MessageBlock, MessageExt};
use context_management_contracts::session::{
    MessageId, MessageRevision, SessionCloseReason, SessionClosedPayload,
};
use context_management_contracts::session_management::compact::{
    CleanupReason, CompactCompletedArgs, CompactDirection, CompactEngine, CompactError,
    CompactRequest, CompactTrigger, CompactionFailure,
};
use context_management_contracts::session_management::service::compact::{
    CompactCompletedEvent, CompactService,
};
use cordis_plugin_sdk::sdk::FunctionPlugin;
use cordis_plugin_sdk::{
    Context, Listener, ListenerOptions, PluginRunContext, ResourceError, Runtime,
};
use core_contracts::{CancellationToken, ModelRef, SessionId, TurnId};
use model_access_contracts::inference::ToolSchema;
use support::window_model::mount_window_model;

const SESSION: &str = "s";
const WINDOW: u32 = 200_000;
const SUMMARY_MARKER: &str = "prepared summary marker 5d1e";
/// 摘要消息正文固定带有的前缀。
const COMPACT_SUMMARY_PREFIX: &str = "Compact summary\n";
/// 上下文服务报告的当前上下文 token 数：大于预备摘要的估算值，收益性校验因此通过。
const CURRENT_TOKENS: u64 = 140_000;

/// 压缩主流程需要的最小上下文服务视图：返回空的系统提示与消息列表。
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
    ) -> BoxFuture<'a, Result<Option<NormalizedTokenUsage>, ViewError>> {
        Box::pin(async move {
            Ok(Some(NormalizedTokenUsage {
                input_tokens: CURRENT_TOKENS,
                ..Default::default()
            }))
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

/// 收益性校验的「压缩后」消息列表里摘要消息的标识：预备插件以占位操作标识构造。
const PREPARED_PLACEHOLDER_SUMMARY_ID: &str = "compact-summary-prepared-placeholder";

#[derive(Clone)]
struct FakeMeter {
    tokens: Arc<Mutex<u64>>,
    failing: Arc<AtomicBool>,
}

/// 计量服务替身的句柄：用例运行中改写当前上下文的 token 数，或让计量失败。
#[derive(Clone)]
struct MeterHandle {
    tokens: Arc<Mutex<u64>>,
    failing: Arc<AtomicBool>,
}

impl MeterHandle {
    /// 改写计量服务对「当前上下文」报告的 token 数。
    fn set_tokens(&self, tokens: u64) {
        *self.tokens.lock().unwrap() = tokens;
    }

    /// 让之后的计量失败。
    fn fail(&self) {
        self.failing.store(true, Ordering::SeqCst);
    }
}

impl ContextTokenMeterApi for FakeMeter {
    fn get_token(
        &self,
        _session_id: &SessionId,
        messages: &[Message],
        _tools: &[ToolSchema],
        _model: &ModelRef,
        _input_only: bool,
    ) -> Result<u64, MeterError> {
        if self.failing.load(Ordering::SeqCst) {
            return Err(MeterError::EstimateFailed("test".to_owned()));
        }
        // 带占位摘要消息的列表是收益性校验的「压缩后」消息列表，按正文字符数估算，使它的
        // token 数小于当前上下文；其余列表（轮次开始时的会话消息、收益性校验的「当前上下文」，
        // 压缩之后可能带有真实的压缩边界）报告配置的固定 token 数。
        let after_compaction = messages
            .iter()
            .any(|message| message.head().id.0 == PREPARED_PLACEHOLDER_SUMMARY_ID);
        if !after_compaction {
            return Ok(*self.tokens.lock().unwrap());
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
            context_window: u64::from(WINDOW),
            max_input: u64::from(WINDOW),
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

#[derive(Clone, Debug, PartialEq, Eq)]
struct GenerationRecord {
    trigger: CompactTrigger,
    instructions: Option<String>,
}

/// 记录摘要生成调用的压缩引擎：摘要正文带调用序号，可让下一次调用暂不返回或返回失败。
///
/// 预备摘要的后台生成与主流程回退到默认路径的生成都经过这里，调用次数因此能区分
/// 「命中预备摘要」（不新增调用）与「回退」（新增 1 次调用）。
#[derive(Clone)]
struct FakeEngine {
    generations: Arc<Mutex<Vec<GenerationRecord>>>,
    gate: Arc<Mutex<Option<tokio::sync::oneshot::Receiver<()>>>>,
    result: Arc<Mutex<Result<(), CompactError>>>,
}

impl FakeEngine {
    fn generations(&self) -> Vec<GenerationRecord> {
        self.generation_guard().clone()
    }

    fn generation_guard(&self) -> std::sync::MutexGuard<'_, Vec<GenerationRecord>> {
        self.generations
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// 让接下来的一次摘要生成等到 `release` 发出后才返回。
    fn hold_next_generation(&self) -> tokio::sync::oneshot::Sender<()> {
        let (release, gate) = tokio::sync::oneshot::channel();
        *self.gate.lock().unwrap() = Some(gate);
        release
    }

    fn fail_generations(&self) {
        *self.result.lock().unwrap() = Err(CompactError::Engine("engine unavailable".to_owned()));
    }

    /// 让接下来与之后的摘要生成返回中止。
    fn abort_generations(&self) {
        *self.result.lock().unwrap() = Err(CompactError::Aborted);
    }

    /// 让之后的摘要生成恢复成功。
    fn succeed_generations(&self) {
        *self.result.lock().unwrap() = Ok(());
    }
}

impl CompactEngine for FakeEngine {
    fn compact<'a>(
        &'a self,
        _session_id: &'a SessionId,
        _request: &RequestContext,
        instructions: Option<String>,
        _direction: Option<CompactDirection>,
        _message_id: Option<MessageId>,
    ) -> BoxFuture<
        'a,
        Result<
            context_management_contracts::session_management::compact::CompactSummary,
            CompactError,
        >,
    > {
        let label = {
            let mut generations = self.generation_guard();
            generations.push(GenerationRecord {
                trigger: CompactTrigger::Auto,
                instructions,
            });
            generations.len()
        };
        let result = self.result.lock().unwrap().clone();
        let gate = self.gate.lock().unwrap().take();
        Box::pin(async move {
            if let Some(gate) = gate {
                let _ = gate.await;
            }
            match result {
                Ok(()) => Ok(format!("{SUMMARY_MARKER} generation={label}").into()),
                Err(error) => Err(error),
            }
        })
    }
}

struct Harness {
    _runtime: Runtime,
    root: Context,
    session: support::FakeSession,
    engine: FakeEngine,
    completed: Arc<Mutex<Vec<CompactCompletedArgs>>>,
    /// token 计量服务替身的句柄；未挂载计量服务时为空。
    meter: Option<MeterHandle>,
    /// 用户设置插件所在的临时目录；须存活到断言结束，未挂载设置时为空。
    _settings_dir: Option<tempfile::TempDir>,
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

async fn harness(tokens: u64) -> Harness {
    let (runtime, root) = support::runtime();
    let session = support::FakeSession::new();
    let session_id = SessionId::from(SESSION);
    session.register(&session_id);
    session.set_messages(vec![
        support::user_message("m1", "first"),
        support::user_message("m2", "second"),
    ]);
    root.plugin(support::FakeSessionPlugin, Arc::new(session.clone()))
        .await
        .unwrap();
    let meter = Some(mount_meter(&root, tokens).await);
    mount_window_model(&root, WINDOW).await;
    let engine = mount_compact(&root).await;
    let completed = mount_completed_counter(&root).await;
    root.plugin(CompactPreparePlugin, ()).await.unwrap();
    Harness {
        _runtime: runtime,
        root,
        session,
        engine,
        completed,
        meter,
        _settings_dir: None,
    }
}

/// 同 [`harness`]，但先挂载真实的用户设置插件：`settings` 是用户设置文件的内容。
async fn harness_with_user_settings(tokens: u64, settings: &str) -> Harness {
    let (runtime, root) = support::runtime();
    let session = support::FakeSession::new();
    let session_id = SessionId::from(SESSION);
    session.register(&session_id);
    session.set_messages(vec![
        support::user_message("m1", "first"),
        support::user_message("m2", "second"),
    ]);
    root.plugin(support::FakeSessionPlugin, Arc::new(session.clone()))
        .await
        .unwrap();
    let settings_dir = mount_user_settings(&root, settings).await;
    let meter = Some(mount_meter(&root, tokens).await);
    mount_window_model(&root, WINDOW).await;
    let engine = mount_compact(&root).await;
    let completed = mount_completed_counter(&root).await;
    root.plugin(CompactPreparePlugin, ()).await.unwrap();
    Harness {
        _runtime: runtime,
        root,
        session,
        engine,
        completed,
        meter,
        _settings_dir: Some(settings_dir),
    }
}

/// 不挂载 token 计量服务的夹具：收益性校验取不到 token 数时不交付预备摘要。
async fn harness_without_meter() -> Harness {
    let (runtime, root) = support::runtime();
    let session = support::FakeSession::new();
    let session_id = SessionId::from(SESSION);
    session.register(&session_id);
    session.set_messages(vec![
        support::user_message("m1", "first"),
        support::user_message("m2", "second"),
    ]);
    root.plugin(support::FakeSessionPlugin, Arc::new(session.clone()))
        .await
        .unwrap();
    mount_window_model(&root, WINDOW).await;
    let engine = mount_compact(&root).await;
    let completed = mount_completed_counter(&root).await;
    root.plugin(CompactPreparePlugin, ()).await.unwrap();
    Harness {
        _runtime: runtime,
        root,
        session,
        engine,
        completed,
        meter: None,
        _settings_dir: None,
    }
}

async fn mount_meter(root: &Context, tokens: u64) -> MeterHandle {
    let handle = MeterHandle {
        tokens: Arc::new(Mutex::new(tokens)),
        failing: Arc::new(AtomicBool::new(false)),
    };
    let captured = FakeMeter {
        tokens: Arc::clone(&handle.tokens),
        failing: Arc::clone(&handle.failing),
    };
    root.plugin(
        FunctionPlugin::new("test.meter", move |run: PluginRunContext, _: Arc<()>| {
            let captured = captured.clone();
            async move {
                run.provide(Arc::new(ContextTokenMeterService {
                    api: Box::new(captured),
                }))?;
                Ok::<_, ResourceError>(())
            }
        }),
        (),
    )
    .await
    .unwrap();
    handle
}

/// 挂载真实的用户设置插件：设置文件写在临时目录下的 `settings/user/settings.json`，与自动
/// 压缩插件的用例同一做法。返回的临时目录须存活到断言结束。
async fn mount_user_settings(root: &Context, settings: &str) -> tempfile::TempDir {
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

/// 挂载压缩主流程与记录调用的引擎；预备摘要的后台生成和主流程的生成都走这个引擎。
async fn mount_compact(root: &Context) -> FakeEngine {
    let engine = FakeEngine {
        generations: Arc::default(),
        gate: Arc::default(),
        result: Arc::new(Mutex::new(Ok(()))),
    };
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
    let registered = engine.clone();
    root.get::<CompactService>()
        .unwrap()
        .call(move |service: &CompactService, _| service.api.register_engine(Box::new(registered)))
        .unwrap()
        .unwrap();
    engine
}

async fn mount_completed_counter(root: &Context) -> Arc<Mutex<Vec<CompactCompletedArgs>>> {
    let completed = Arc::new(Mutex::new(Vec::new()));
    let captured = Arc::clone(&completed);
    root.plugin(
        FunctionPlugin::new(
            "test.compact-completed",
            move |run: PluginRunContext, _: Arc<()>| {
                let captured = Arc::clone(&captured);
                async move {
                    run.on(Listener::<CompactCompletedEvent>::observer(move |_, args| {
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
    completed
}

/// 发布一次轮次开始阶段事件；`turn` 为空时表示通知里没有轮次标识。
fn turn_start(root: &Context, turn: &str) {
    turn_stage(root, turn, LoopStage::TurnStart);
}

/// 为主会话发布一次任意阶段的轮次通知；`turn` 为空时表示通知里没有轮次标识。
fn turn_stage(root: &Context, turn: &str, stage: LoopStage) {
    emit_stage(root, SESSION, turn, stage);
}

/// 为指定会话发布一次轮次阶段通知；`turn` 为空时表示通知里没有轮次标识。
fn emit_stage(root: &Context, session: &str, turn: &str, stage: LoopStage) {
    let notification = LoopStageNotification {
        session_id: SessionId::from(session),
        run_id: RunId::new("r"),
        turn_id: (!turn.is_empty()).then(|| TurnId::new(turn)),
        stage,
    };
    root.emit::<LoopStageEvent>(support::agent_runtime_events::stage_event(notification))
        .unwrap();
}

async fn settle() {
    tokio::time::sleep(Duration::from_millis(60)).await;
}

/// 等到压缩引擎被调用 `count` 次；超过 5 秒返回 `false`。
async fn wait_for_generations(engine: &FakeEngine, count: usize) -> bool {
    tokio::time::timeout(Duration::from_secs(5), async {
        while engine.generations().len() < count {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .is_ok()
}

/// 以触发来源为自动调用一次压缩主流程，返回会话里提交的摘要正文。
///
/// 命中预备摘要时不再调用引擎；未命中时主流程回退到默认路径，由引擎再生成一次。
async fn request_auto(root: &Context) -> Result<String, CompactionFailure> {
    request_as(
        root,
        SESSION,
        CompactTrigger::Auto,
        support::model_ref("model-a"),
    )
    .await
}

/// 以指定的会话、触发来源与模型调用一次压缩主流程，返回会话里提交的摘要正文。
async fn request_as(
    root: &Context,
    session: &str,
    trigger: CompactTrigger,
    model: ModelRef,
) -> Result<String, CompactionFailure> {
    let session_id = SessionId::from(session);
    let request = CompactRequest {
        operation_id: "op".to_owned(),
        trigger,
        custom_instructions: None,
        message_id: None,
        direction: None,
        model,
        deadline: Instant::now() + Duration::from_secs(30),
        cancellation: CancellationToken::new(),
    };
    root.get::<CompactService>()
        .unwrap()
        .call_async(move |service, _| async move {
            service
                .api
                .request_compaction(&session_id, request)
                .await
                .map(|committed| committed.summary_text)
        })
        .await
        .unwrap()
}

fn session_messages(session: &support::FakeSession) -> Vec<Message> {
    session.messages_snapshot()
}

/// 去掉摘要前缀后的摘要正文。
fn plain_summary(summary_text: &str) -> &str {
    summary_text
        .strip_prefix(COMPACT_SUMMARY_PREFIX)
        .unwrap_or(summary_text)
}

/// SDV for 后台预生成：上下文达到预备档位时在后台生成摘要，不阻塞轮次。
///
/// # Brief
/// 预备开关开启，token 数 140000（档位 135000），发布轮次开始阶段事件，断言后台调用
/// `generate_summary` 1 次，触发来源为自动、自定义指令为空。
#[tokio::test]
async fn turn_start_above_prepare_level_generates_summary_in_background() {
    let _env = support::env_lock::env_lock();
    set_prepare_switch(true);
    let harness = harness(140_000).await;

    turn_start(&harness.root, "t1");
    settle().await;

    assert_eq!(
        harness.engine.generations(),
        vec![GenerationRecord {
            trigger: CompactTrigger::Auto,
            instructions: None,
        }]
    );
}

/// SDV for 后台预生成：未达到预备档位时不生成摘要。
///
/// # Brief
/// 预备开关开启，token 数 100000，发布轮次开始阶段事件，断言 `generate_summary` 调用 0 次。
#[tokio::test]
async fn turn_start_below_prepare_level_does_not_generate() {
    let _env = support::env_lock::env_lock();
    set_prepare_switch(true);
    let harness = harness(100_000).await;

    turn_start(&harness.root, "t1");
    settle().await;

    assert!(harness.engine.generations().is_empty());
}

/// SDV for 后台预生成：预备开关未开启时不生成摘要。
///
/// # Brief
/// 预备功能关闭，token 数 140000，发布轮次开始阶段事件，断言 `generate_summary` 调用 0 次。
#[tokio::test]
async fn turn_start_does_not_generate_when_switch_is_off() {
    let _env = support::env_lock::env_lock();
    set_prepare_switch(false);
    let harness = harness(140_000).await;

    turn_start(&harness.root, "t1");
    settle().await;

    assert!(harness.engine.generations().is_empty());
}

/// SDV for 后台预生成：同一前缀不重复生成。
///
/// # Brief
/// 预备开关开启，token 数 140000，消息不变时连续发布两次轮次开始阶段事件，断言
/// `generate_summary` 调用 1 次。
#[tokio::test]
async fn same_prefix_does_not_generate_twice() {
    let _env = support::env_lock::env_lock();
    set_prepare_switch(true);
    let harness = harness(140_000).await;

    turn_start(&harness.root, "t1");
    turn_start(&harness.root, "t2");
    settle().await;

    assert_eq!(harness.engine.generations().len(), 1);
}

/// SDV for 开关重读：运行中改写开关，下一次轮次开始按新值生效。
///
/// # Brief
/// 预备功能关闭时发布一次轮次开始，随后设置 `CODEAGENT3_PREPARED_COMPACTION=1` 再发布一次，
/// 断言第一次不生成、第二次生成 1 次。
#[tokio::test]
async fn switch_change_takes_effect_on_next_turn_start() {
    let _env = support::env_lock::env_lock();
    set_prepare_switch(false);
    let harness = harness(140_000).await;

    turn_start(&harness.root, "t1");
    settle().await;
    set_prepare_switch(true);
    turn_start(&harness.root, "t2");
    settle().await;

    assert_eq!(harness.engine.generations().len(), 1);
}

/// SDV for 用户设置叠加：用户调低自动压缩阈值比例后，预备档位随之下降，原本未达档位的
/// 上下文也会预生成。
///
/// # Brief
/// 预备开关开启，窗口 200000，token 数 100000，用户设置服务已挂载且 `autoCompactThrd` 为 0.3；
/// 发布轮次开始阶段事件，断言 `generate_summary` 调用 1 次（阈值比例下限为 50%，0.3 按下限计：
/// 自动阈值 180000 降为 100000，预备档位 135000 降为 75000，token 数已达到）。
#[tokio::test]
async fn user_threshold_lowers_the_prepare_level() {
    let _env = support::env_lock::env_lock();
    set_prepare_switch(true);
    let harness = harness_with_user_settings(100_000, r#"{"autoCompactThrd": 0.3}"#).await;

    turn_start(&harness.root, "t1");
    settle().await;

    assert_eq!(
        harness.engine.generations(),
        vec![GenerationRecord {
            trigger: CompactTrigger::Auto,
            instructions: None,
        }]
    );
}

/// SDV for 用户设置叠加：用户关闭自动压缩后不预生成摘要，即使上下文已超过窗口的四分之三。
///
/// # Brief
/// 预备开关开启，窗口 200000，token 数 170000，用户设置服务已挂载且 `autoCompactEnabled` 为
/// false；发布轮次开始阶段事件，断言 `generate_summary` 调用 0 次。自动压缩关闭时预备摘要
/// 不会被使用，不为其消耗一次模型调用。
#[tokio::test]
async fn user_disabled_auto_compact_skips_prepare_above_three_quarters() {
    let _env = support::env_lock::env_lock();
    set_prepare_switch(true);
    let harness = harness_with_user_settings(170_000, r#"{"autoCompactEnabled": false}"#).await;

    turn_start(&harness.root, "t1");
    settle().await;

    assert!(
        harness.engine.generations().is_empty(),
        "{:?}",
        harness.engine.generations()
    );
}

/// SDV for 用户设置叠加：用户关闭自动压缩后，上下文未达窗口四分之三时同样不预生成摘要。
///
/// # Brief
/// 预备开关开启，窗口 200000，token 数 140000，用户设置服务已挂载且 `autoCompactEnabled` 为
/// false；发布轮次开始阶段事件，断言 `generate_summary` 调用 0 次。
#[tokio::test]
async fn user_disabled_auto_compact_skips_prepare() {
    let _env = support::env_lock::env_lock();
    set_prepare_switch(true);
    let harness = harness_with_user_settings(140_000, r#"{"autoCompactEnabled": false}"#).await;

    turn_start(&harness.root, "t1");
    settle().await;

    assert!(
        harness.engine.generations().is_empty(),
        "{:?}",
        harness.engine.generations()
    );
}

/// SDV for 摘要失效：压缩完成后该会话的预备摘要不再交付。
///
/// # Brief
/// 预备摘要已就绪且尚未交付，直接发布该会话的 `session-management/compact/completed`；再以触发来源为自动调用
/// 压缩，断言压缩引擎只被主流程调用 1 次（回退到默认路径），提交的摘要不是预备摘要。
#[tokio::test]
async fn compaction_completed_invalidates_prepared_scope() {
    let _env = support::env_lock::env_lock();
    set_prepare_switch(true);
    let harness = harness(140_000).await;
    turn_start(&harness.root, "t1");
    settle().await;
    // 预备摘要已就绪：后台生成调用过引擎 1 次，这里不触发压缩，作用域仍保留。
    assert_eq!(harness.engine.generations().len(), 1);

    harness
        .root
        .emit::<CompactCompletedEvent>(envelope_for::<CompactCompletedEvent, _>(
            &SessionId::from(SESSION),
            CompactCompletedArgs {
                operation_id: "other".to_owned(),
                reason: CleanupReason::CompactCompleted,
                trigger: CompactTrigger::Auto,
                query_source: QuerySource("compact".to_owned()),
                revision: MessageRevision {
                    revision_id: "2".to_owned(),
                },
            },
        ))
        .unwrap();
    assert_eq!(harness.completed.lock().unwrap().len(), 1);

    let committed = request_auto(&harness.root)
        .await
        .expect("the fallback compaction must commit");
    // 压缩完成使预备作用域失效：这次压缩回退到默认路径，引擎被调用 1 次。
    assert_eq!(harness.engine.generations().len(), 2);
    assert_eq!(
        plain_summary(&committed),
        format!("{SUMMARY_MARKER} generation=2")
    );
}

/// SDV for 摘要失效：会话关闭后该会话的预备摘要不再交付。
///
/// # Brief
/// 预备摘要已就绪且尚未交付，直接发布 `session-management/session/next/closed`；再以触发来源为自动调用压缩，
/// 断言压缩引擎只被主流程调用 1 次（回退到默认路径），提交的摘要不是预备摘要。
#[tokio::test]
async fn session_closed_clears_prepared_scope() {
    let _env = support::env_lock::env_lock();
    set_prepare_switch(true);
    let harness = harness(140_000).await;
    turn_start(&harness.root, "t1");
    settle().await;
    assert_eq!(harness.engine.generations().len(), 1);

    harness
        .root
        .emit::<SessionClosedEvent>(envelope_for::<SessionClosedEvent, _>(
            &SessionId::from(SESSION),
            SessionClosedPayload {
                cwd: None,
                reason: SessionCloseReason::Other,
                parent_session_id: None,
                parent_type: None,
            },
        ))
        .unwrap();

    let committed = request_auto(&harness.root)
        .await
        .expect("the fallback compaction must commit");
    // 会话关闭使预备作用域失效：这次压缩回退到默认路径，引擎被调用 1 次。
    assert_eq!(harness.engine.generations().len(), 2);
    assert_eq!(
        plain_summary(&committed),
        format!("{SUMMARY_MARKER} generation=2")
    );
}

/// SDV for 收益性校验：取不到 token 数时不交付预备摘要。
///
/// # Brief
/// 不挂载 token 计量服务，预备开关开启，轮次开始后不产生后台生成（轮次开始的档位判定同样
/// 需要计量）；以触发来源为自动调用压缩，断言压缩引擎被调用 1 次、压缩提交成功。
#[tokio::test]
async fn prepared_summary_is_not_delivered_when_tokens_are_unavailable() {
    let _env = support::env_lock::env_lock();
    set_prepare_switch(true);
    let harness = harness_without_meter().await;
    turn_start(&harness.root, "t1");
    settle().await;
    assert!(harness.engine.generations().is_empty());

    let committed = request_auto(&harness.root)
        .await
        .expect("the engine path must commit without a meter");
    assert_eq!(harness.engine.generations().len(), 1);
    assert_eq!(
        plain_summary(&committed),
        format!("{SUMMARY_MARKER} generation=1")
    );
}

/// SDV for 冷却：后台生成失败后进入冷却期，冷却期内不再预生成，也不交付预备摘要。
///
/// # Brief
/// 让后台生成返回失败，发布轮次开始，断言引擎被调用 1 次；再次发布轮次开始，断言生成调用
/// 次数仍为 1；随后以触发来源为自动调用压缩，断言走引擎路径（引擎再被调用 1 次）。
#[tokio::test]
async fn failed_generation_enters_cooldown_and_falls_back_to_the_engine() {
    let _env = support::env_lock::env_lock();
    set_prepare_switch(true);
    let harness = harness(140_000).await;
    harness.engine.fail_generations();
    turn_start(&harness.root, "t1");
    settle().await;
    assert_eq!(harness.engine.generations().len(), 1);

    turn_start(&harness.root, "t2");
    settle().await;
    // 冷却期内不预生成：生成调用次数不变。
    assert_eq!(harness.engine.generations().len(), 1);
    harness.engine.succeed_generations();

    let committed = request_auto(&harness.root)
        .await
        .expect("the engine path must commit during the cooldown");
    // 冷却期内不交付预备摘要：压缩回退到默认路径，引擎再被调用 1 次。
    assert_eq!(harness.engine.generations().len(), 2);
    assert_eq!(
        plain_summary(&committed),
        format!("{SUMMARY_MARKER} generation=2")
    );
}

/// SDV for 在途等待：压缩触发时预备摘要仍在生成，等待生成完成后交付。
///
/// # Brief
/// 让后台生成暂不返回，以触发来源为自动调用压缩，过 300 毫秒后断言压缩请求仍未结束；放行后
/// 断言压缩提交的是预备摘要，引擎没有被再调用。
#[tokio::test]
async fn triggered_waits_for_inflight_generation() {
    let _env = support::env_lock::env_lock();
    set_prepare_switch(true);
    let harness = harness(140_000).await;
    let release = harness.engine.hold_next_generation();
    turn_start(&harness.root, "t1");
    settle().await;
    assert_eq!(harness.engine.generations().len(), 1);
    let root = harness.root.clone();
    let asking = tokio::spawn(async move { request_auto(&root).await });

    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(
        !asking.is_finished(),
        "the compaction must wait for the inflight generation"
    );
    release.send(()).unwrap();

    let committed = asking
        .await
        .unwrap()
        .expect("the prepared summary must be committed");
    assert_eq!(
        plain_summary(&committed),
        format!("{SUMMARY_MARKER} generation=1")
    );
    assert_eq!(harness.engine.generations().len(), 1);
}

/// SDV for 等待超时：在途生成超过等待上限后不交付预备摘要。
///
/// # Brief
/// 把等待上限设为 1 秒，让后台生成一直不返回，以触发来源为自动调用压缩，断言约 1 秒后
/// 压缩回退到默认路径并提交，引擎被调用 2 次。
#[tokio::test]
async fn triggered_falls_back_after_wait_timeout() {
    let _env = support::env_lock::env_lock();
    set_prepare_switch(true);
    // SAFETY: 本用例持有环境变量锁，串行改动进程级配置。
    unsafe { std::env::set_var("CODEAGENT3_PREPARED_COMPACTION_TIMEOUT_MS", "1000") };
    let harness = harness(140_000).await;
    let _withheld = harness.engine.hold_next_generation();
    turn_start(&harness.root, "t1");
    settle().await;

    // 等待上限在压缩触发时读取：触发期间必须保持 1 秒的设置。
    let started = Instant::now();
    let outcome = request_auto(&harness.root).await;
    let waited = started.elapsed();
    // SAFETY: 本用例持有环境变量锁；断言前恢复默认值，避免影响后续用例。
    unsafe { std::env::remove_var("CODEAGENT3_PREPARED_COMPACTION_TIMEOUT_MS") };

    let committed = outcome.expect("the fallback compaction must commit");
    assert!(waited >= Duration::from_millis(900), "waited {waited:?}");
    assert!(waited < Duration::from_millis(5_000), "waited {waited:?}");
    // 等待超时后主流程回退到默认路径：第 1 次是被扣住的后台生成，第 2 次是回退生成。
    assert_eq!(harness.engine.generations().len(), 2);
    assert_eq!(
        plain_summary(&committed),
        format!("{SUMMARY_MARKER} generation=2")
    );
}

/// SDV for 在途生成：生成进行中追加消息不重启生成，交付时保留锚点之后追加的消息。
///
/// # Brief
/// 让后台生成暂不返回，生成期间会话追加 1 条消息并再次发布轮次开始，断言引擎没有被再次
/// 调用、被扣住的生成仍在等待放行；放行后以触发来源为自动调用压缩，提交的是这次生成的
/// 摘要，会话里保留着锚点之后追加的消息。
#[tokio::test]
async fn messages_appended_during_a_generation_do_not_restart_it() {
    let _env = support::env_lock::env_lock();
    set_prepare_switch(true);
    let harness = harness(140_000).await;
    let release = harness.engine.hold_next_generation();
    turn_start(&harness.root, "t1");
    settle().await;
    assert_eq!(harness.engine.generations().len(), 1);

    let mut appended = session_messages(&harness.session);
    appended.push(support::user_message("m3", "appended"));
    harness.session.set_messages(appended);
    turn_start(&harness.root, "t2");
    settle().await;
    // 锚点之后追加的消息不在作用域覆盖的范围里：生成中的摘要仍然适用，不重启生成。
    assert_eq!(
        harness.engine.generations().len(),
        1,
        "a running generation must not be restarted by appended messages"
    );
    release
        .send(())
        .expect("the running generation still waits for its release");
    settle().await;

    let committed = request_auto(&harness.root)
        .await
        .expect("the finished generation must be committed");
    assert_eq!(
        plain_summary(&committed),
        format!("{SUMMARY_MARKER} generation=1")
    );
    // 命中这次生成的预备摘要：压缩没有再调用引擎。
    assert_eq!(harness.engine.generations().len(), 1);
    // 锚点之后追加的消息原样保留在摘要之后。
    let ids: Vec<String> = session_messages(&harness.session)
        .into_iter()
        .map(|message| message.head().id.0.clone())
        .collect();
    assert_eq!(ids, ["compact-boundary-op", "compact-summary-op", "m3"]);
}

/// SDV for 沿用：已就绪的摘要不会因为锚点之后追加消息而重新生成。
///
/// # Brief
/// 上下文 140000 个 token 时预生成并就绪；追加 1 条消息并再次发布轮次开始，断言引擎仍只
/// 被调用 1 次；随后以触发来源为自动调用压缩，提交的是这份摘要，追加的消息原样保留。
#[tokio::test]
async fn appended_messages_keep_the_ready_summary() {
    let _env = support::env_lock::env_lock();
    set_prepare_switch(true);
    let harness = harness(140_000).await;
    turn_start(&harness.root, "t1");
    settle().await;
    assert_eq!(harness.engine.generations().len(), 1);

    let mut appended = session_messages(&harness.session);
    appended.push(support::user_message("m3", "appended"));
    harness.session.set_messages(appended);
    turn_start(&harness.root, "t2");
    settle().await;
    assert_eq!(
        harness.engine.generations().len(),
        1,
        "a ready summary is kept when messages are appended after its anchor"
    );

    let committed = request_auto(&harness.root)
        .await
        .expect("the kept summary must be committed");
    assert_eq!(
        plain_summary(&committed),
        format!("{SUMMARY_MARKER} generation=1")
    );
    let ids: Vec<String> = session_messages(&harness.session)
        .into_iter()
        .map(|message| message.head().id.0.clone())
        .collect();
    assert_eq!(ids, ["compact-boundary-op", "compact-summary-op", "m3"]);
}

/// SDV for 丢弃与冷却：已有作用域不再匹配时丢弃并进入冷却，冷却结束后重新检测并生成。
///
/// # Brief
/// 设置 `CODEAGENT3_PREPARED_COMPACTION_COOLDOWN_MS=300`；预备摘要就绪（锚点为第 2 条消息）
/// 后会话回退：第 2 条消息被换成新消息 `m3`。发布轮次开始，断言引擎仍只被调用 1 次（旧
/// 摘要被丢弃）；冷却期内再发布轮次开始，断言调用次数仍为 1；等待 600 毫秒后第三次发布
/// 轮次开始，断言引擎再被调用 1 次；随后以触发来源为自动调用压缩，提交的是第 2 次生成的摘要。
#[tokio::test]
async fn stale_scope_is_discarded_and_regenerated_after_the_cooldown() {
    let _env = support::env_lock::env_lock();
    set_prepare_switch(true);
    let _cooldown = ScopedEnv::set(&[("CODEAGENT3_PREPARED_COMPACTION_COOLDOWN_MS", "300")]);
    let harness = harness(140_000).await;
    turn_start(&harness.root, "t1");
    settle().await;
    assert_eq!(harness.engine.generations().len(), 1);

    harness.session.set_messages(vec![
        support::user_message("m1", "first"),
        support::user_message("m3", "rewritten"),
    ]);
    turn_start(&harness.root, "t2");
    settle().await;
    assert_eq!(
        harness.engine.generations().len(),
        1,
        "the stale summary is discarded without an immediate regeneration"
    );

    turn_start(&harness.root, "t3");
    settle().await;
    assert_eq!(
        harness.engine.generations().len(),
        1,
        "no generation is started during the cooldown"
    );

    tokio::time::sleep(Duration::from_millis(600)).await;
    turn_start(&harness.root, "t4");
    assert!(wait_for_generations(&harness.engine, 2_usize).await);

    let committed = request_auto(&harness.root)
        .await
        .expect("the regenerated summary must be committed");
    assert_eq!(
        plain_summary(&committed),
        format!("{SUMMARY_MARKER} generation=2")
    );
    assert_eq!(harness.engine.generations().len(), 2);
}

#[path = "codeagent_compact_prepare/knobs.rs"]
mod knobs;
use knobs::ScopedEnv;
#[path = "codeagent_compact_prepare/guards.rs"]
mod guards;
#[path = "codeagent_compact_prepare/lifecycle.rs"]
mod lifecycle;
#[path = "codeagent_compact_prepare/mount.rs"]
mod mount;
#[path = "codeagent_compact_prepare/pipeline.rs"]
mod pipeline;
#[path = "codeagent_compact_prepare/savings.rs"]
mod savings;
#[path = "codeagent_compact_prepare/validation.rs"]
mod validation;
