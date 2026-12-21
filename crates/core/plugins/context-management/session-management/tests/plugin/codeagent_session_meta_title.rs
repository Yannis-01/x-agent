//! `session-meta-title` 的 Cordis 装配测试：真实运行时挂载 `transcript` / `session-meta` /
//! `session-meta-title`，验证标题事实经 session-meta 提交、占位标题不落盘、用户命名优先，
//! `pre/session-meta-change` 上的 AI 覆盖门控真的接进了 waterfall，以及 `loop.stage` 的
//! `TurnStart` 在后台触发标题生成（同一会话单飞）。消息视图由内存版 `SessionService` 提供。

use codeagent_plugin_session_management::ContextServiceSnapshot;
use codeagent_plugin_session_management::codeagent::event_envelope::unpack;
use std::convert::Infallible;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use super::support::agent_runtime_events::stage_event;
use super::support::{FakeSession, FakeSessionPlugin, assistant_message, user_message};
use super::support::{InMemoryBackend, ModelRef, SessionId};
use crate::support::fake_model::{
    FakeModel, ModelCallLog, Reply, empty_catalog, fake_catalog, fake_model, fixed_selector,
    recorded_calls, user_text,
};
use agent_runtime_contracts::execution_and_scheduling::ids::RunId;
use agent_runtime_contracts::services::execution_and_scheduling::events::LoopStageEvent;
use agent_runtime_contracts::services::execution_and_scheduling::{
    LoopStage, LoopStageNotification,
};
use codeagent_plugin_session_management::codeagent::session::codec::init_entry;
use codeagent_plugin_session_management::codeagent::session_meta::SessionMetaConfig;
use codeagent_plugin_session_management::codeagent::transcript::Transcript;
use codeagent_plugin_session_management::plugin::codeagent::session_meta::SessionMetaPlugin;
use codeagent_plugin_session_management::plugin::codeagent::session_meta_title::SessionMetaTitlePlugin;
use context_management_contracts::EventEnvelope;
use context_management_contracts::context::context_token_meter::PermissionMode;
use context_management_contracts::session::service::session_meta::SessionMetaUpdatedEvent;
use context_management_contracts::session::service::{SessionMetaService, SessionMetaTitleService};
use context_management_contracts::session::session_meta::{
    MetaError, SessionMetaUpdatedPayload, SetSessionMetaParams,
};
use context_management_contracts::session::session_meta_title::TitleSource;
use context_management_contracts::transcript::service::TranscriptService;
use cordis_plugin_sdk::{
    Context, FiberHandle, InjectSpec, Listener, ListenerOptions, PluginRunContext, PreparedPlugin,
    Runtime, Service, sdk::FunctionPlugin,
};
use core_contracts::{ModelRole, TurnId};
use model_access_contracts::services::LlmRuntime;
use serde_json::{Value, json};
use tokio::runtime::Handle;

/// 订阅到的会话更新通知：外层会话标识在前，业务属性在后。
type RecordedUpdates = Arc<std::sync::Mutex<Vec<(SessionId, SessionMetaUpdatedPayload)>>>;

/// 装配好的最小运行时：真实插件 + 内存转录 + 一个已登记转录与会话服务的会话。
struct Mounted {
    runtime: Runtime,
    fibers: Vec<FiberHandle>,
    backend: InMemoryBackend,
    session: SessionId,
    messages: Arc<FakeSession>,
}

impl Mounted {
    async fn start(dir: &Path) -> Self {
        Self::start_with(dir, None).await
    }

    /// 同 [`Self::start`]；`catalog` 为 `Some` 时先发布模型目录，标题插件才能调用模型。
    async fn start_with(dir: &Path, catalog: Option<Arc<LlmRuntime>>) -> Self {
        let (runtime, fibers, backend, messages) = mount_runtime_with_catalog(dir, catalog).await;
        let session = seed_session(runtime.context(), dir).await;
        messages.register(&session);
        Self {
            runtime,
            fibers,
            backend,
            session,
            messages,
        }
    }

    /// 取走标题插件的句柄，由测试决定何时让它退役。
    fn take_title_plugin(&mut self) -> FiberHandle {
        self.fibers.pop().expect("标题插件最后挂载")
    }

    async fn dispose(self) {
        for fiber in self.fibers.into_iter().rev() {
            fiber.dispose().await.unwrap();
        }
    }

    fn title(&self) -> Arc<SessionMetaTitleService> {
        self.runtime
            .context()
            .service_snapshot::<SessionMetaTitleService>()
            .unwrap()
    }

    /// 本会话已落盘的 `ai_title`；标题插件退役后仍可读取。
    async fn ai_title(&self) -> Option<Value> {
        self.meta()
            .api
            .get_session_meta(&self.session, "session-meta-title", "ai_title")
            .await
            .unwrap()
    }

    /// 本会话某个标题字段的原始值。
    async fn title_field(&self, name: &str) -> Option<Value> {
        self.meta()
            .api
            .get_session_meta(&self.session, "session-meta-title", name)
            .await
            .unwrap()
    }

    fn meta(&self) -> Arc<SessionMetaService> {
        self.runtime
            .context()
            .service_snapshot::<SessionMetaService>()
            .unwrap()
    }

    /// 以本插件身份直接写入一个字段（模拟另一条写入路径或 AI 生成路径）。
    async fn write_field(&self, name: &str, value: Value) {
        self.meta()
            .api
            .set_session_meta(SetSessionMetaParams {
                session_id: self.session.clone(),
                plugin_name: "session-meta-title".to_owned(),
                name: name.to_owned(),
                value,
                operation_id: None,
                expected_revision: None,
                expected_metadata_projection_revision: None,
            })
            .await
            .unwrap();
    }

    /// 本会话已提交的 `MetadataChanged` 事实。
    fn facts(&self) -> Vec<Value> {
        self.backend
            .entries(&self.session)
            .into_iter()
            .filter(|entry| {
                entry["type"] == "attachment"
                    && entry["subtype"]
                        .as_str()
                        .is_some_and(|subtype| subtype.starts_with("metadata-change/"))
            })
            .collect()
    }
}

/// 挂载内存版 `SessionService` 与 `transcript` / `session-meta` / `session-meta-title` 三个
/// 真实插件；`catalog` 为 `Some` 时在挂载标题插件之前先发布模型目录 `LlmRuntime`。
async fn mount_runtime_with_catalog(
    dir: &Path,
    catalog: Option<Arc<LlmRuntime>>,
) -> (Runtime, Vec<FiberHandle>, InMemoryBackend, Arc<FakeSession>) {
    let runtime = Runtime::new(Handle::current());
    let ctx = runtime.context();
    let backend = InMemoryBackend::new();
    let mut fibers = Vec::new();
    let messages = Arc::new(FakeSession::new());
    fibers.push(
        ctx.spawn(PreparedPlugin::prepare(FakeSessionPlugin, Arc::clone(&messages)).unwrap())
            .await
            .unwrap(),
    );
    if let Some(catalog) = catalog {
        fibers.push(
            ctx.plugin(
                FunctionPlugin::new(
                    "test.model-catalog",
                    |ctx: PluginRunContext, catalog: Arc<Arc<LlmRuntime>>| async move {
                        ctx.provide((*catalog).clone()).unwrap();
                        // 标题生成经选模服务取小模型；测试里固定解析到假小模型。
                        ctx.provide(Arc::new(fixed_selector(crate::support::model_ref("small"))))
                            .unwrap();
                        Ok::<_, Infallible>(())
                    },
                )
                .inject(InjectSpec::none()),
                catalog,
            )
            .await
            .unwrap(),
        );
    }
    fibers.push(
        ctx.spawn(PreparedPlugin::prepare(Transcript::new(), ()).unwrap())
            .await
            .unwrap(),
    );
    ctx.service_snapshot::<TranscriptService>()
        .unwrap()
        .api
        .register_store(Box::new(backend.clone()))
        .unwrap();
    fibers.push(
        ctx.spawn(
            PreparedPlugin::prepare(
                SessionMetaPlugin,
                SessionMetaConfig {
                    db_path: Some(dir.join("session_meta.db")),
                    ..Default::default()
                },
            )
            .unwrap(),
        )
        .await
        .unwrap(),
    );
    fibers.push(
        ctx.spawn(PreparedPlugin::prepare(SessionMetaTitlePlugin, ()).unwrap())
            .await
            .unwrap(),
    );
    (runtime, fibers, backend, messages)
}

/// 为一个会话登记转录并写入 init 条目，使其元数据事实能按会话路由。
async fn seed_session(ctx: Context, dir: &Path) -> SessionId {
    let session = SessionId::from("title");
    seed_transcript(ctx, dir, &session, true).await;
    session
}

/// 为一个会话登记转录并写入 init 条目；`registered` 为假时不登记为活跃会话，它就像服务
/// 重启后尚未加载的会话一样，在本进程没有活跃登记。
async fn seed_transcript(ctx: Context, dir: &Path, session: &SessionId, registered: bool) {
    let transcript = ctx.service_snapshot::<TranscriptService>().unwrap();
    transcript
        .api
        .create_transcripts(session, dir, None)
        .await
        .unwrap();
    transcript
        .api
        .append_entry(
            session,
            init_entry(
                session,
                dir,
                PermissionMode::Default,
                None,
                None,
                None,
                "2026-12-01T00:00:00.000Z",
            ),
            None,
            None,
        )
        .await
        .unwrap();
    if registered {
        ctx.service_snapshot::<SessionMetaService>()
            .unwrap()
            .lifecycle
            .session_opened(session);
    }
}

// ─── loop-stage 的 TurnStart 触发标题生成 ───────────────────────────────────────

/// 一次轮次开始通知。
fn turn_start(session: &SessionId) -> LoopStageNotification {
    LoopStageNotification {
        session_id: session.clone(),
        run_id: RunId::new("run-1"),
        turn_id: Some(TurnId::new("turn-1")),
        stage: LoopStage::TurnStart,
    }
}

/// 一个声明为小模型、按 `reply` 回复的假模型。
fn small_model(reply: Reply, calls: &ModelCallLog) -> FakeModel {
    fake_model("small", ModelRole::Small, reply, calls)
}

/// 等到假模型被调用 `count` 次；超时返回目前已记录的调用数。
async fn calls_settled_at(calls: &ModelCallLog, count: usize) -> usize {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if recorded_calls(calls).len() >= count {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .ok();
    recorded_calls(calls).len()
}

/// 等到会话的显示标题变成 `expected`；超时返回 `None`。
///
/// 首条轮次开始时 `first_prompt` 会先落盘，显示链在这之后才出现 AI 标题，所以这里按
/// 期望值轮询，而不是「显示标题非空」。
async fn title_within(mounted: &Mounted, expected: &str) -> Option<String> {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let title = mounted
                .title()
                .api
                .get_title(&mounted.session)
                .await
                .unwrap();
            if title.as_deref() == Some(expected) {
                return title;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap_or(None)
}

/// 发布一次轮次开始并等全部监听器结束，返回耗时。
async fn dispatch_turn_start(ctx: &Context, payload: LoopStageNotification) -> Duration {
    let started = Instant::now();
    ctx.parallel::<LoopStageEvent>(stage_event(payload))
        .await
        .unwrap();
    started.elapsed()
}

/// 用户命名不要求会话在本进程打开：未打开的会话（服务重启后尚未加载，或已经关闭）同样可以
/// 改名，标题是转录里的事实。
#[tokio::test]
async fn a_user_title_reaches_a_session_that_is_not_open_in_this_process() {
    let dir = tempfile::tempdir().unwrap();
    let mounted = Mounted::start(dir.path()).await;
    let unopened = SessionId::from("unopened");
    seed_transcript(mounted.runtime.context(), dir.path(), &unopened, false).await;

    mounted
        .title()
        .api
        .save_custom_title(&unopened, "Renamed", TitleSource::User, None)
        .await
        .unwrap();

    assert_eq!(
        mounted
            .title()
            .api
            .get_title(&unopened)
            .await
            .unwrap()
            .as_deref(),
        Some("Renamed")
    );
}

#[tokio::test]
async fn turn_start_generates_the_ai_title() {
    let dir = tempfile::tempdir().unwrap();
    let calls = ModelCallLog::default();
    let catalog = Arc::new(fake_catalog(&[small_model(
        Reply::Text("Fix login"),
        &calls,
    )]));
    let mounted = Mounted::start_with(dir.path(), Some(catalog)).await;
    mounted
        .messages
        .set_messages(vec![user_message("m-1", "why does login fail")]);

    mounted
        .runtime
        .context()
        .emit::<LoopStageEvent>(stage_event(turn_start(&mounted.session)))
        .unwrap();

    assert_eq!(
        title_within(&mounted, "Fix login").await,
        Some("Fix login".to_owned()),
        "轮次开始后应生成 AI 标题"
    );
    let recorded = recorded_calls(&calls);
    let [call] = recorded.as_slice() else {
        panic!("应调用一次模型，实际 {} 次", recorded.len())
    };
    assert_eq!(call.model, "small");
    assert_eq!(user_text(call), "why does login fail");
    assert_eq!(call.session_id.as_ref(), Some(&mounted.session));
    mounted.dispose().await;
}

#[tokio::test]
async fn the_conversation_in_the_message_view_is_the_description() {
    let dir = tempfile::tempdir().unwrap();
    let calls = ModelCallLog::default();
    let catalog = Arc::new(fake_catalog(&[small_model(
        Reply::Text("Fix login"),
        &calls,
    )]));
    let mounted = Mounted::start_with(dir.path(), Some(catalog)).await;
    mounted.messages.set_messages(vec![
        user_message("m-1", "first question"),
        assistant_message("m-2", "Looking into it"),
        user_message("m-3", "second question"),
    ]);

    mounted
        .runtime
        .context()
        .emit::<LoopStageEvent>(stage_event(turn_start(&mounted.session)))
        .unwrap();

    assert_eq!(calls_settled_at(&calls, 1).await, 1, "应调用一次模型");
    assert_eq!(
        user_text(&recorded_calls(&calls)[0]),
        "first question\nLooking into it\nsecond question",
        "描述应取自会话消息视图里的对话文本"
    );
    mounted.dispose().await;
}

#[tokio::test]
async fn slash_command_turns_take_the_command_name() {
    let dir = tempfile::tempdir().unwrap();
    let calls = ModelCallLog::default();
    let catalog = Arc::new(fake_catalog(&[small_model(
        Reply::Text("Fix login"),
        &calls,
    )]));
    let mounted = Mounted::start_with(dir.path(), Some(catalog)).await;
    mounted
        .messages
        .set_messages(vec![user_message("m-1", "/fix login")]);

    mounted
        .runtime
        .context()
        .emit::<LoopStageEvent>(stage_event(turn_start(&mounted.session)))
        .unwrap();

    assert_eq!(
        title_within(&mounted, "fix").await,
        Some("fix".to_owned()),
        "斜杠命令应直接取命令名作标题"
    );
    assert!(recorded_calls(&calls).is_empty(), "斜杠命令不得调用模型");
    mounted.dispose().await;
}

/// 没有登记的会话取不到消息视图：不调用模型，也不影响事件发布。
#[tokio::test]
async fn turn_start_for_an_unregistered_session_is_ignored() {
    let dir = tempfile::tempdir().unwrap();
    let calls = ModelCallLog::default();
    let catalog = Arc::new(fake_catalog(&[small_model(
        Reply::Text("Fix login"),
        &calls,
    )]));
    let mounted = Mounted::start_with(dir.path(), Some(catalog)).await;

    mounted
        .runtime
        .context()
        .emit::<LoopStageEvent>(stage_event(turn_start(&SessionId::from("unknown"))))
        .unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;

    assert!(
        recorded_calls(&calls).is_empty(),
        "取不到消息视图不得调用模型"
    );
    mounted.dispose().await;
}

/// AI 标题落盘后由 session-meta 发布一次 `session/updated`。
#[tokio::test]
async fn an_ai_title_is_announced_as_session_updated() {
    let dir = tempfile::tempdir().unwrap();
    let calls = ModelCallLog::default();
    let catalog = Arc::new(fake_catalog(&[small_model(
        Reply::Text("Fix login"),
        &calls,
    )]));
    let mounted = Mounted::start_with(dir.path(), Some(catalog)).await;
    let updates = Arc::new(std::sync::Mutex::new(Vec::new()));
    mounted
        .runtime
        .context()
        .plugin(
            FunctionPlugin::new(
                "test.session-updates",
                |ctx: PluginRunContext, updates: Arc<RecordedUpdates>| async move {
                    ctx.on(Listener::<SessionMetaUpdatedEvent>::observer(
                        move |_ctx, envelope: EventEnvelope<SessionMetaUpdatedPayload>| {
                            let (session_id, payload) = unpack(envelope);
                            let updates = Arc::clone(&updates);
                            async move {
                                updates.lock().unwrap().push((session_id, payload));
                                Ok(())
                            }
                        },
                    )
                    .options(ListenerOptions::global()))
                        .map_err(std::io::Error::other)?;
                    Ok::<_, std::io::Error>(())
                },
            )
            .inject(InjectSpec::none()),
            Arc::clone(&updates),
        )
        .await
        .unwrap();
    mounted
        .messages
        .set_messages(vec![user_message("m-1", "why does login fail")]);

    mounted
        .runtime
        .context()
        .emit::<LoopStageEvent>(stage_event(turn_start(&mounted.session)))
        .unwrap();
    assert_eq!(
        title_within(&mounted, "Fix login").await,
        Some("Fix login".to_owned()),
        "轮次开始后应生成 AI 标题"
    );

    assert!(
        ai_title_update(&updates, &mounted.session).await.is_some(),
        "AI 标题落盘后应发布 session/updated"
    );
    mounted.dispose().await;
}

/// 等到本会话出现携带 `ai_title` 变更项的 `session/updated`；超时返回 `None`。
async fn ai_title_update(
    updates: &RecordedUpdates,
    session: &SessionId,
) -> Option<SessionMetaUpdatedPayload> {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let found = updates
                .lock()
                .unwrap()
                .iter()
                .find(|update| {
                    update.0 == *session
                        && update
                            .1
                            .changed_entries
                            .iter()
                            .any(|entry| entry.name == "ai_title")
                })
                .cloned()
                .map(|(_, payload)| payload);
            if found.is_some() {
                return found;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .ok()
    .flatten()
}

/// 标题生成在后台进行：等全部监听器结束的发布方不应被模型调用拖住。
#[tokio::test]
async fn turn_start_dispatch_does_not_wait_for_the_model() {
    let dir = tempfile::tempdir().unwrap();
    let calls = ModelCallLog::default();
    let catalog = Arc::new(fake_catalog(&[small_model(Reply::Hang, &calls)]));
    let mounted = Mounted::start_with(dir.path(), Some(catalog)).await;
    mounted
        .messages
        .set_messages(vec![user_message("m-1", "hi")]);

    let elapsed =
        dispatch_turn_start(&mounted.runtime.context(), turn_start(&mounted.session)).await;

    assert!(
        elapsed < Duration::from_secs(1),
        "发布轮次开始不得等待标题生成，实际耗时 {elapsed:?}"
    );
    assert_eq!(calls_settled_at(&calls, 1).await, 1, "后台应已发起模型调用");
    assert_eq!(mounted.ai_title().await, None, "模型未回复时不得落盘");
    mounted.dispose().await;
}

/// 插件退役不等模型回复，退役之后进行中的生成不得再落盘。
#[tokio::test]
async fn retiring_the_title_plugin_abandons_a_running_generation() {
    let dir = tempfile::tempdir().unwrap();
    let calls = ModelCallLog::default();
    let catalog = Arc::new(fake_catalog(&[small_model(
        Reply::After(Duration::from_millis(300), "Fix login"),
        &calls,
    )]));
    let mut mounted = Mounted::start_with(dir.path(), Some(catalog)).await;
    mounted
        .messages
        .set_messages(vec![user_message("m-1", "why does login fail")]);
    let title_plugin = mounted.take_title_plugin();
    mounted
        .runtime
        .context()
        .emit::<LoopStageEvent>(stage_event(turn_start(&mounted.session)))
        .unwrap();
    assert_eq!(
        calls_settled_at(&calls, 1).await,
        1,
        "生成应已进行到模型调用"
    );

    let started = Instant::now();
    title_plugin.dispose().await.unwrap();
    let elapsed = started.elapsed();

    assert!(
        elapsed < Duration::from_millis(200),
        "插件退役不得等待标题生成，实际耗时 {elapsed:?}"
    );
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(
        mounted.ai_title().await,
        None,
        "插件退役后，进行中的生成不得再落盘"
    );
    mounted.dispose().await;
}

#[tokio::test]
async fn a_user_named_session_is_not_renamed_on_turn_start() {
    let dir = tempfile::tempdir().unwrap();
    let calls = ModelCallLog::default();
    let catalog = Arc::new(fake_catalog(&[small_model(
        Reply::Text("Generated name"),
        &calls,
    )]));
    let mounted = Mounted::start_with(dir.path(), Some(catalog)).await;
    mounted
        .messages
        .set_messages(vec![user_message("m-1", "why does login fail")]);
    mounted
        .title()
        .api
        .save_custom_title(&mounted.session, "Chosen by user", TitleSource::User, None)
        .await
        .unwrap();

    mounted
        .runtime
        .context()
        .emit::<LoopStageEvent>(stage_event(turn_start(&mounted.session)))
        .unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;

    assert!(
        recorded_calls(&calls).is_empty(),
        "用户已命名时不得调用模型"
    );
    assert_eq!(
        mounted.ai_title().await,
        None,
        "用户已命名时不得写入 AI 标题"
    );
    mounted.dispose().await;
}

#[tokio::test]
async fn later_turns_do_not_regenerate_an_existing_ai_title() {
    let dir = tempfile::tempdir().unwrap();
    let calls = ModelCallLog::default();
    let catalog = Arc::new(fake_catalog(&[small_model(
        Reply::Text("Fix login"),
        &calls,
    )]));
    let mounted = Mounted::start_with(dir.path(), Some(catalog)).await;
    mounted
        .messages
        .set_messages(vec![user_message("m-1", "why does login fail")]);
    mounted
        .runtime
        .context()
        .emit::<LoopStageEvent>(stage_event(turn_start(&mounted.session)))
        .unwrap();
    assert_eq!(
        title_within(&mounted, "Fix login").await,
        Some("Fix login".to_owned())
    );

    mounted
        .runtime
        .context()
        .emit::<LoopStageEvent>(stage_event(turn_start(&mounted.session)))
        .unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;

    assert_eq!(
        recorded_calls(&calls).len(),
        1,
        "已有 AI 标题时，后续轮次不得再次调用模型"
    );
    assert_eq!(
        mounted.ai_title().await,
        Some(json!("Fix login")),
        "已有 AI 标题应保持不变"
    );
    mounted.dispose().await;
}

/// 三个标题字段各自独立落盘：`ai_title`、`custom_title`、`first_prompt` 互不覆盖。
#[tokio::test]
async fn the_three_title_fields_are_stored_separately() {
    let dir = tempfile::tempdir().unwrap();
    let calls = ModelCallLog::default();
    let catalog = Arc::new(fake_catalog(&[small_model(
        Reply::Text("Fix login"),
        &calls,
    )]));
    let mounted = Mounted::start_with(dir.path(), Some(catalog)).await;
    mounted
        .messages
        .set_messages(vec![user_message("m-1", "why does login fail")]);

    mounted
        .runtime
        .context()
        .emit::<LoopStageEvent>(stage_event(turn_start(&mounted.session)))
        .unwrap();
    assert_eq!(
        title_within(&mounted, "Fix login").await,
        Some("Fix login".to_owned())
    );

    assert_eq!(
        mounted.title_field("first_prompt").await,
        Some(json!("why does login fail")),
        "首条用户提示单独落盘"
    );
    assert_eq!(
        mounted.title_field("ai_title").await,
        Some(json!("Fix login")),
        "模型标题单独落盘"
    );
    assert_eq!(mounted.title_field("custom_title").await, None);

    mounted
        .title()
        .api
        .save_custom_title(&mounted.session, "Chosen by user", TitleSource::User, None)
        .await
        .unwrap();
    assert_eq!(
        mounted.title_field("custom_title").await,
        Some(json!("Chosen by user"))
    );
    assert_eq!(
        mounted.title_field("ai_title").await,
        Some(json!("Fix login")),
        "用户命名不覆盖 ai_title"
    );
    assert_eq!(
        mounted.title_field("first_prompt").await,
        Some(json!("why does login fail")),
        "用户命名不覆盖 first_prompt"
    );
    mounted.dispose().await;
}

/// 同一会话已有生成在途时，新的轮次开始不再触发第二次生成。
#[tokio::test]
async fn a_second_turn_start_while_generating_does_not_start_another_generation() {
    let dir = tempfile::tempdir().unwrap();
    let calls = ModelCallLog::default();
    let catalog = Arc::new(fake_catalog(&[small_model(
        Reply::After(Duration::from_millis(200), "Fix login"),
        &calls,
    )]));
    let mounted = Mounted::start_with(dir.path(), Some(catalog)).await;
    mounted
        .messages
        .set_messages(vec![user_message("m-1", "why does login fail")]);

    mounted
        .runtime
        .context()
        .emit::<LoopStageEvent>(stage_event(turn_start(&mounted.session)))
        .unwrap();
    assert_eq!(
        calls_settled_at(&calls, 1).await,
        1,
        "首次触发应已进行到模型调用"
    );

    mounted
        .runtime
        .context()
        .emit::<LoopStageEvent>(stage_event(turn_start(&mounted.session)))
        .unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(
        recorded_calls(&calls).len(),
        1,
        "生成在途时不得再触发第二次生成"
    );

    assert_eq!(
        title_within(&mounted, "Fix login").await,
        Some("Fix login".to_owned()),
        "在途的第一次生成应正常落盘"
    );
    mounted
        .runtime
        .context()
        .emit::<LoopStageEvent>(stage_event(turn_start(&mounted.session)))
        .unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(
        recorded_calls(&calls).len(),
        1,
        "已有 AI 标题时后续轮次不得再生成"
    );
    mounted.dispose().await;
}

/// 生成失败后凭证随任务释放，同时按会话退避：退避期内后续轮次直接跳过，不重发模型调用。
///
/// 凭证必须随生成结束释放，否则这个会话会被永久挡住，退避结束后也生成不出标题。
#[tokio::test]
async fn a_failed_generation_releases_the_in_flight_guard_and_defers_the_retry() {
    let dir = tempfile::tempdir().unwrap();
    let calls = ModelCallLog::default();
    let catalog = Arc::new(fake_catalog(&[fake_model(
        "small",
        ModelRole::Small,
        Reply::Fail,
        &calls,
    )]));
    let mounted = Mounted::start_with(dir.path(), Some(catalog)).await;
    mounted
        .messages
        .set_messages(vec![user_message("m-1", "why does login fail")]);

    mounted
        .runtime
        .context()
        .emit::<LoopStageEvent>(stage_event(turn_start(&mounted.session)))
        .unwrap();
    assert_eq!(calls_settled_at(&calls, 1).await, 1, "首次触发应调用模型");

    // 在途凭证已释放：等待在途生成应立即返回，而不是等满 timeout。
    let waited = Instant::now();
    mounted
        .title()
        .api
        .wait_pending_title(&mounted.session, Duration::from_millis(500))
        .await;
    assert!(
        waited.elapsed() < Duration::from_millis(400),
        "失败不得占住在途凭证，实际耗时 {:?}",
        waited.elapsed()
    );

    mounted
        .runtime
        .context()
        .emit::<LoopStageEvent>(stage_event(turn_start(&mounted.session)))
        .unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(
        recorded_calls(&calls).len(),
        1,
        "失败退避期内后续轮次不得重发注定失败的调用"
    );
    assert_eq!(mounted.ai_title().await, None, "失败不落盘");
    mounted.dispose().await;
}

#[tokio::test]
async fn user_title_is_committed_as_metadata_fact() {
    let dir = tempfile::tempdir().unwrap();
    let mounted = Mounted::start(dir.path()).await;
    mounted
        .title()
        .api
        .save_custom_title(&mounted.session, "  Fix login  ", TitleSource::User, None)
        .await
        .unwrap();
    let facts = mounted.facts();
    assert_eq!(facts.len(), 1);
    assert_eq!(facts[0]["plugin_name"], json!("session-meta-title"));
    assert_eq!(facts[0]["name"], json!("custom_title"));
    assert_eq!(facts[0]["value"], json!("Fix login"));
    mounted.dispose().await;
}

#[tokio::test]
async fn placeholder_title_leaves_no_fact() {
    let dir = tempfile::tempdir().unwrap();
    let mounted = Mounted::start(dir.path()).await;
    mounted
        .title()
        .api
        .save_custom_title(&mounted.session, "New session", TitleSource::User, None)
        .await
        .unwrap();
    assert!(mounted.facts().is_empty(), "占位标题不得产生事实");
    mounted.dispose().await;
}

#[tokio::test]
async fn ai_title_is_rejected_after_user_naming() {
    let dir = tempfile::tempdir().unwrap();
    let mounted = Mounted::start(dir.path()).await;
    mounted
        .title()
        .api
        .save_custom_title(&mounted.session, "Fix login", TitleSource::User, None)
        .await
        .unwrap();
    let error = mounted
        .meta()
        .api
        .set_session_meta(SetSessionMetaParams {
            session_id: mounted.session.clone(),
            plugin_name: "session-meta-title".to_owned(),
            name: "ai_title".to_owned(),
            value: json!("generated"),
            operation_id: None,
            expected_revision: None,
            expected_metadata_projection_revision: None,
        })
        .await
        .unwrap_err();
    assert!(
        matches!(error, MetaError::Rejected { .. }),
        "用户命名后 AI 标题必须被拒绝，实际：{error:?}"
    );
    assert_eq!(mounted.facts().len(), 1, "被拦下的写入不得落盘");
    mounted.dispose().await;
}

#[tokio::test]
async fn first_prompt_is_the_display_fallback() {
    let dir = tempfile::tempdir().unwrap();
    let mounted = Mounted::start(dir.path()).await;
    mounted
        .write_field("first_prompt", json!("why does login fail"))
        .await;
    assert_eq!(
        mounted
            .title()
            .api
            .get_title(&mounted.session)
            .await
            .unwrap(),
        Some("why does login fail".to_owned())
    );
    mounted.dispose().await;
}

#[tokio::test]
async fn ai_title_precedes_first_prompt() {
    let dir = tempfile::tempdir().unwrap();
    let mounted = Mounted::start(dir.path()).await;
    mounted
        .write_field("first_prompt", json!("why does login fail"))
        .await;
    mounted
        .write_field("ai_title", json!("Login failure"))
        .await;
    assert_eq!(
        mounted
            .title()
            .api
            .get_title(&mounted.session)
            .await
            .unwrap(),
        Some("Login failure".to_owned()),
        "AI 标题优先于首条提示"
    );
    mounted.dispose().await;
}

/// 标题插件把模型目录声明为可选依赖：目录缺席时仍能激活，在场时经 `ctx.get` 解析。
#[test]
fn title_plugin_declares_the_model_catalog_as_optional() {
    let dependencies = PreparedPlugin::prepare(SessionMetaTitlePlugin, ())
        .unwrap()
        .dependencies()
        .entries();
    let catalog = dependencies
        .iter()
        .find(|dependency| dependency.name == LlmRuntime::NAME)
        .expect("标题插件应声明模型目录依赖");
    assert!(!catalog.required, "模型目录缺席不得阻止标题插件激活");
}

/// 模型目录已发布时，标题插件照常激活并发布可用的标题服务。
#[tokio::test]
async fn title_plugin_activates_with_a_published_model_catalog() {
    let dir = tempfile::tempdir().unwrap();
    let catalog = Arc::new(empty_catalog(ModelRef {
        provider_id: Some("test".into()),
        model_id: "model".into(),
    }));
    let (runtime, fibers, _backend, _messages) =
        mount_runtime_with_catalog(dir.path(), Some(catalog)).await;
    let session = seed_session(runtime.context(), dir.path()).await;

    let service = runtime
        .context()
        .service_snapshot::<SessionMetaTitleService>()
        .expect("模型目录在场时标题服务应已发布");
    assert_eq!(
        service.api.get_title(&session).await.unwrap(),
        None,
        "新会话还没有任何标题字段"
    );
    service
        .api
        .save_custom_title(&session, "Fix login", TitleSource::User, None)
        .await
        .unwrap();
    assert_eq!(
        service.api.get_title(&session).await.unwrap(),
        Some("Fix login".to_owned())
    );

    for fiber in fibers.into_iter().rev() {
        fiber.dispose().await.unwrap();
    }
}
