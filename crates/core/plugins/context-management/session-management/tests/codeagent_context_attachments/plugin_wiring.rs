//! 真实插件的依赖装配：`ContextAttachmentsPlugin` 必须在自己的 `inject` 里声明计量服务，
//! 挂载进运行时的实例才能用它做预算裁剪与静态段限流。其余用例直接构造
//! `ContextAttachments`，用的是测试替身的依赖声明，覆盖不到插件入口。

use super::*;
use codeagent_plugin_session_management::ContextServiceSnapshot;
use context_management_contracts::context::service::ContextAttachmentsService;

/// 计量替身：每条消息 30k token，上下文窗口 100k。
/// 预算与静态段上限都是 max(20k, 50k) = 50k，两条附件只装得下第一条。
fn budget_meter() -> FakeMeter {
    FakeMeter {
        per_message_tokens: 30_000_u64,
        window: Some(100_000_u64),
        last_usage: None,
    }
}

/// 按宿主的顺序挂载：计量服务 → 会话替身 → 真实的附件插件。
async fn mount_with_meter(root: &Context, fake: Arc<FakeSession>) {
    mount_meter(root, budget_meter()).await;
    root.plugin(support::FakeSessionPlugin, fake).await.unwrap();
    root.plugin(ContextAttachmentsPlugin, ()).await.unwrap();
}

/// 轮次结束的生命周期事件：真实插件在它上面收集附件并写入会话。
async fn dispatch_turn_end(root: &Context, session: &SessionId) {
    use agent_runtime_contracts::execution_and_scheduling::{LoopPayload, RunId, UsageSummary};
    use agent_runtime_contracts::services::execution_and_scheduling::events::LoopLifecycleWaterfall;
    use agent_runtime_contracts::services::execution_and_scheduling::{
        LoopLifecycleHook, LoopLifecycleStage,
    };
    let hook = LoopLifecycleHook {
        session_id: session.clone(),
        run_id: RunId::new("run-test"),
        turn_id: Some(TurnId::new("turn-test")),
        stage: LoopLifecycleStage::AfterTurnEnd,
        payload: LoopPayload::default(),
        // 用量字段不在本用例的关注点内，给中性值。
        run_usage: UsageSummary::default(),
        turn_usage: None,
    };
    let payload = root
        .waterfall::<LoopLifecycleWaterfall, _, _>(hook, |hook| async move { Ok(hook.payload) })
        .await
        .unwrap();
    drop(payload);
}

#[tokio::test]
async fn mounted_plugin_drops_collected_attachments_over_budget() {
    let _env = env_lock(false);
    let (runtime, root) = support::runtime();
    let fake = Arc::new(FakeSession::new());
    let session = SessionId::from("s");
    fake.register(&session);
    mount_with_meter(&root, fake.clone()).await;
    collector(&root, "test.oversized", |_| {
        vec![
            text_attachment(FILE_SUBTYPE, "a"),
            text_attachment(FILE_SUBTYPE, "b"),
        ]
    })
    .await;

    dispatch_turn_end(&root, &session).await;

    assert_eq!(attachment_texts(&fake.messages_snapshot()), vec!["a"]);
    drop(runtime);
}

#[tokio::test]
async fn mounted_plugin_truncates_static_sections_over_limit() {
    let _env = env_lock(false);
    let (runtime, root) = support::runtime();
    let fake = Arc::new(FakeSession::new());
    let session = SessionId::from("s");
    fake.register(&session);
    mount_with_meter(&root, fake).await;
    let attachments = root
        .service_snapshot::<ContextAttachmentsService>()
        .unwrap();
    attachments
        .api
        .register_static_section("first", static_section("a"))
        .unwrap();
    attachments
        .api
        .register_static_section("second", static_section("b"))
        .unwrap();
    // `collect_type` 是契约保留的兼容字段，静态段求值只读上下文窗口与模型。
    #[allow(deprecated)]
    let context = AttachmentContext {
        session_id: session,
        collect_type: CollectType::TurnStart,
        messages: Vec::new(),
        context_window: 100_000_u64,
        model: support::model_ref("test-model"),
    };

    // 两段共 60k > max(20k, 50k)，从尾部截掉第二段。
    assert_eq!(
        raw_attachment_texts(&attachments.api.static_attachments(&context).unwrap()),
        vec!["a"]
    );
    drop(runtime);
}
