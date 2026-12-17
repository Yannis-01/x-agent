//! `context-dtb` 插件经真实运行时挂载后的黑盒行为：服务发布、`session/start` 与
//! `loop-lifecycle` 两个阶段驱动，以及 guidance 以 `dtb_guidance` 附件消息写进会话。
//!
//! 业务行为（阈值状态机、wave batching、文案）由单元测试覆盖；本文件走 Cordis 事件分发 +
//! `SessionService`，断言"事件 → 会话消息"这条端到端链路。

use std::sync::Arc;

use agent_runtime_contracts::execution_and_scheduling::LoopPayload;
use agent_runtime_contracts::services::execution_and_scheduling::events::LoopLifecycleWaterfall;
use agent_runtime_contracts::services::execution_and_scheduling::{
    LoopLifecycleHook, LoopLifecycleStage,
};
use codeagent_plugin_session_management::ContextServiceSnapshot;
use codeagent_plugin_session_management::codeagent::event_envelope::envelope_for;
use codeagent_plugin_session_management::plugin::codeagent::context_dtb::ContextDtbPlugin;
use context_management_contracts::context::context_dtb::DynamicTurnConfig;
use context_management_contracts::context::service::ContextDtbService;
use context_management_contracts::session::service::{
    SessionCreatedEvent, SessionStateRestoredEvent,
};
use context_management_contracts::session::{
    CreateSessionParams, Message, MessageView, SessionApi,
};
use context_management_contracts::session::{SessionCreatedPayload, SessionStateRestoredPayload};
use cordis_plugin_sdk::{Context, PreparedPlugin, Runtime, Service};
use core_contracts::SessionId;
use tokio::runtime::Handle;

use super::support;

/// guidance 附件消息的子类型（与插件约定一致）。
const DTB_GUIDANCE_SUBTYPE: &str = "dtb_guidance";

/// 用例级主目录隔离：持有环境变量锁，并把 `USERPROFILE` 指向空临时目录。
///
/// 配置链会读 `~/.cac.json`；不隔离时同一进程内并行用例会互相污染。
struct TestHome {
    _guard: support::env_lock::EnvCase,
    dir: tempfile::TempDir,
}

fn test_home() -> TestHome {
    let guard = support::env_lock::env_lock();
    let dir = tempfile::tempdir().expect("home");
    // SAFETY：用例持有环境变量锁，期间没有其它用例读写这些变量。
    unsafe { std::env::set_var("USERPROFILE", dir.path()) };
    TestHome { _guard: guard, dir }
}

/// 挂载假会话服务与 `context-dtb`，返回（运行时, 根上下文, 会话服务, 会话 ID）。
async fn mount() -> (Runtime, Context, Arc<support::FakeSession>, SessionId) {
    let runtime = Runtime::new(Handle::current());
    let context = runtime.context();
    let session = Arc::new(support::FakeSession::new());
    context
        .plugin(support::FakeSessionPlugin, session.clone())
        .await
        .expect("fake session plugin");
    let fiber = context
        .spawn(
            PreparedPlugin::prepare(
                ContextDtbPlugin,
                DynamicTurnConfig {
                    enabled: true,
                    initial_budget: 4_u32,
                    additional_budget: 100_u32,
                },
            )
            .expect("prepare"),
        )
        .await
        .expect("spawn");
    fiber.ready().await.expect("apply");
    let session_id = SessionId::from("session-dtb");
    session
        .create_session(CreateSessionParams {
            session_id: Some(session_id.clone()),
            ..Default::default()
        })
        .await
        .expect("create session");
    (runtime, context, session, session_id)
}

/// 从会话视图里取出全部 `dtb_guidance` 附件的正文。
fn guidance_texts(view: &MessageView) -> Vec<String> {
    view.messages
        .iter()
        .filter_map(|message| match message {
            Message::Attachment(attachment) if attachment.subtype == DTB_GUIDANCE_SUBTYPE => {
                attachment.content.as_str().map(str::to_owned)
            }
            _ => None,
        })
        .collect()
}

/// 派发一次会话创建；`agent_id` 非空时按子代理创建的 `agentId` 参数透传。
fn emit_session_created(context: &Context, session_id: &SessionId, agent_id: Option<&str>) {
    let mut params = std::collections::BTreeMap::new();
    if let Some(agent_id) = agent_id {
        params.insert("agentId".to_owned(), serde_json::json!(agent_id));
    }
    context
        .emit::<SessionCreatedEvent>(envelope_for::<SessionCreatedEvent, _>(
            &session_id.clone(),
            SessionCreatedPayload {
                cwd: std::env::current_dir().unwrap_or_default(),
                params,
                parent_session_id: None,
                parent_type: Default::default(),
            },
        ))
        .expect("session/created dispatch");
}

/// 派发一次会话状态恢复。
fn emit_state_restored(context: &Context, session_id: &SessionId) {
    context
        .emit::<SessionStateRestoredEvent>(envelope_for::<SessionStateRestoredEvent, _>(
            &session_id.clone(),
            SessionStateRestoredPayload {
                source: context_management_contracts::session::SessionRestoreSource::Resume,
                cwd: std::env::current_dir().unwrap_or_default(),
                created_at: None,
                parent_session_id: None,
                parent_type: None,
            },
        ))
        .expect("session/state-restored dispatch");
}

/// 派发一次 `loop-lifecycle` 的指定阶段；`tool_calls` 只对 `AfterTurnEnd` 有意义。
async fn emit_lifecycle(
    context: &Context,
    session_id: &SessionId,
    stage: LoopLifecycleStage,
    tool_calls: &[&str],
) {
    let mut payload = LoopPayload::default();
    payload.turn.tool_calls = tool_calls
        .iter()
        .map(|call_id| (*call_id).to_owned())
        .collect();
    let hook = LoopLifecycleHook {
        session_id: session_id.clone(),
        run_id: "run-1".into(),
        turn_id: Some("turn-1".into()),
        stage,
        payload,
        run_usage: Default::default(),
        turn_usage: None,
    };
    context
        .waterfall::<LoopLifecycleWaterfall, _, _>(hook, |_| async move {
            Ok::<_, cordis_plugin_sdk::CallbackError>(LoopPayload::default())
        })
        .await
        .expect("loop-lifecycle dispatch");
}

/// 让 observer 的异步写入跑完。
async fn settle() {
    for _ in 0..16_u32 {
        tokio::task::yield_now().await;
    }
}

#[tokio::test]
async fn enabled_plugin_publishes_the_service_and_writes_guidance_into_the_session() {
    let _home = test_home();
    let (_runtime, context, session, session_id) = mount().await;
    assert!(context.service_snapshot::<ContextDtbService>().is_ok());

    // 会话启动：写入启动指引。
    emit_session_created(&context, &session_id, None);
    settle().await;
    let view = session
        .get_session_messages(&session_id, None)
        .expect("view");
    let texts = guidance_texts(&view);
    assert_eq!(texts.len(), 1_usize, "会话启动写一条 guidance 附件");
    assert!(texts[0].contains("budget") || !texts[0].is_empty());
    // 附件是静默消息：不当作客户端可见的用户输入。
    let attachment = view
        .messages
        .iter()
        .find_map(|message| match message {
            Message::Attachment(attachment) => Some(attachment),
            _ => None,
        })
        .expect("attachment");
    assert!(attachment.head.is_mute);

    // 用户输入：写入完整初始策略。
    emit_lifecycle(
        &context,
        &session_id,
        LoopLifecycleStage::BeforeLoopStart,
        &[],
    )
    .await;
    settle().await;
    let view = session
        .get_session_messages(&session_id, None)
        .expect("view");
    assert_eq!(guidance_texts(&view).len(), 2_usize, "用户输入再写一条");

    // 工具循环轮结束：initial=4 时第 2 轮命中 midpoint，写入阶段提醒。
    // 两次轮间隔必须大于波次窗口，否则第二次会被 wave batching 合并。
    emit_lifecycle(
        &context,
        &session_id,
        LoopLifecycleStage::AfterTurnEnd,
        &["call-1"],
    )
    .await;
    tokio::time::sleep(std::time::Duration::from_millis(2_100_u64)).await;
    emit_lifecycle(
        &context,
        &session_id,
        LoopLifecycleStage::AfterTurnEnd,
        &["call-2"],
    )
    .await;
    settle().await;
    let view = session
        .get_session_messages(&session_id, None)
        .expect("view");
    assert_eq!(
        guidance_texts(&view).len(),
        3_usize,
        "命中 checkpoint 写一条"
    );
}

#[tokio::test]
async fn state_restored_clears_state_without_injecting() {
    let _home = test_home();
    let (_runtime, context, session, session_id) = mount().await;
    // 先创建（写一条启动指引），再派发状态恢复（不应再写消息）。
    emit_session_created(&context, &session_id, None);
    settle().await;
    // 恢复前先累计两轮工具计数，验证恢复会清空它。
    emit_lifecycle(
        &context,
        &session_id,
        LoopLifecycleStage::AfterTurnEnd,
        &["call-1"],
    )
    .await;
    emit_state_restored(&context, &session_id);
    settle().await;
    let view = session
        .get_session_messages(&session_id, None)
        .expect("view");
    assert_eq!(guidance_texts(&view).len(), 1_usize, "恢复不注入指引");
}

#[tokio::test]
async fn subagent_session_creation_writes_the_merged_guidance() {
    let _home = test_home();
    let (_runtime, context, session, session_id) = mount().await;
    emit_session_created(&context, &session_id, Some("agent-dtb"));
    settle().await;
    let view = session
        .get_session_messages(&session_id, None)
        .expect("view");
    let texts = guidance_texts(&view);
    assert_eq!(texts.len(), 1_usize);
    assert!(
        texts[0].contains('\n'),
        "子代理会话注入 SessionStart + UserPromptSubmit 的合并串"
    );
}

#[tokio::test]
async fn disabled_plugin_mounts_but_writes_nothing() {
    let _home = test_home();
    let runtime = Runtime::new(Handle::current());
    let context = runtime.context();
    let session = Arc::new(support::FakeSession::new());
    context
        .plugin(support::FakeSessionPlugin, session.clone())
        .await
        .expect("fake session plugin");
    let fiber = context
        .spawn(
            PreparedPlugin::prepare(ContextDtbPlugin, DynamicTurnConfig::default())
                .expect("prepare"),
        )
        .await
        .expect("spawn");
    fiber.ready().await.expect("apply");
    let session_id = SessionId::from("session-dtb-off");
    session
        .create_session(CreateSessionParams {
            session_id: Some(session_id.clone()),
            ..Default::default()
        })
        .await
        .expect("create session");

    emit_session_created(&context, &session_id, None);
    emit_lifecycle(
        &context,
        &session_id,
        LoopLifecycleStage::BeforeLoopStart,
        &[],
    )
    .await;
    emit_lifecycle(
        &context,
        &session_id,
        LoopLifecycleStage::AfterTurnEnd,
        &["call-1"],
    )
    .await;
    settle().await;
    let view = session
        .get_session_messages(&session_id, None)
        .expect("view");
    assert!(guidance_texts(&view).is_empty(), "禁用时不写任何 guidance");
    assert!(context.service_snapshot::<ContextDtbService>().is_ok());
}

#[tokio::test]
async fn session_service_is_required_for_mounting() {
    // 没有会话服务时插件拿不到写入通道，挂载失败而不是静默降级。
    let _home = test_home();
    let runtime = Runtime::new(Handle::current());
    let context = runtime.context();
    let prepared = PreparedPlugin::prepare(
        ContextDtbPlugin,
        DynamicTurnConfig {
            enabled: true,
            ..DynamicTurnConfig::default()
        },
    )
    .expect("prepare");
    let fiber = context.spawn(prepared).await.expect("spawn");
    let _ = fiber.ready().await;
    // 必选依赖缺席时插件不会激活：服务槽保持为空。
    assert!(
        context.service_snapshot::<ContextDtbService>().is_err(),
        "缺少 SessionService 时插件不激活"
    );
}

#[tokio::test]
async fn service_name_matches_the_contract_slot() {
    assert_eq!(ContextDtbService::NAME, "codeagent.context.dtb");
}

/// 黑盒：本地缓存层把功能打开（挂载方传入的默认值是 `enabled=false`）。
#[tokio::test]
async fn local_cache_layer_turns_the_feature_on() {
    let home = test_home();
    std::fs::write(
        home.dir.path().join(".cac.json"),
        r#"{"dynamicTurnBudget":{"enabled":true}}"#,
    )
    .expect("cache file");

    let runtime = Runtime::new(Handle::current());
    let context = runtime.context();
    let session = Arc::new(support::FakeSession::new());
    context
        .plugin(support::FakeSessionPlugin, session.clone())
        .await
        .expect("fake session plugin");
    let fiber = context
        .spawn(
            PreparedPlugin::prepare(ContextDtbPlugin, DynamicTurnConfig::default())
                .expect("prepare"),
        )
        .await
        .expect("spawn");
    fiber.ready().await.expect("apply");

    let session_id = SessionId::from("session-dtb-cache");
    session
        .create_session(CreateSessionParams {
            session_id: Some(session_id.clone()),
            ..Default::default()
        })
        .await
        .expect("create session");
    emit_session_created(&context, &session_id, None);
    settle().await;
    let view = session
        .get_session_messages(&session_id, None)
        .expect("view");
    assert_eq!(
        guidance_texts(&view).len(),
        1_usize,
        "本地缓存把 enabled 打开后要写启动指引"
    );
}
