//! 收益性校验的计量口径：挂生产口径的计量服务，保留的尾部里有带 usage 的助手消息时，预备摘要
//! 仍按「摘要加尾部小于当前上下文」判定并交付。
//!
//! 生产口径的计量服务以消息列表里最近一条带 usage 的助手消息为基准估算 token。压缩后的消息
//! 列表保留锚点之后的回复，这些回复的 usage 记录的是压缩前的上下文用量，不能当作压缩后的基准。

use super::*;
use codeagent_plugin_session_management::codeagent::context_token_meter::ContextTokenMeter;
use context_management_contracts::context::NormalizedTokenUsage;

/// 夹具里作为 usage 基准的输入用量：高于预备档位（窗口 200000 时为 135000），也高于前缀下限。
const ANCHORED_INPUT_TOKENS: u64 = 150_000;

/// 同 [`harness`]，但挂生产口径的计量服务，代替按配置回报 token 数的替身。
async fn harness_with_real_meter() -> Harness {
    let (runtime, root) = support::runtime();
    let session = support::FakeSession::new();
    session.register(&SessionId::from(SESSION));
    root.plugin(support::FakeSessionPlugin, Arc::new(session.clone()))
        .await
        .unwrap();
    root.plugin(
        FunctionPlugin::new(
            "test.meter",
            |run: PluginRunContext, _: Arc<()>| async move {
                run.provide(Arc::new(ContextTokenMeterService {
                    api: Box::new(ContextTokenMeter::new()),
                }))?;
                Ok::<_, ResourceError>(())
            },
        ),
        (),
    )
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

/// 带输入用量的助手消息：计量服务把它当作 usage 基准。
fn anchored(id: &str, text: &str, input_tokens: u64) -> Message {
    let mut message = support::assistant_message(id, text);
    message.conversation_mut().unwrap().usage = Some(NormalizedTokenUsage {
        input_tokens,
        cache_creation_input_tokens: 0,
        cache_read_input_tokens: 0,
        output_tokens: 0,
    });
    message
}

/// SDV for 收益性校验的计量口径：锚点之后保留的回复带着压缩前的 usage 时，预备摘要照常交付。
///
/// # Brief
/// 挂生产口径的计量服务。消息为「较长的用户消息、带 150000 输入用量的助手回复、用户消息」时
/// 发布轮次开始，预备摘要就绪；随后会话追加一条带 usage 的助手回复与一条用户消息，以自动触发
/// 调用压缩主流程。断言交付的是预备摘要，压缩引擎只被预备生成调用过 1 次，会话里是边界、摘要
/// 与锚点之后的消息。
#[tokio::test]
async fn prepared_summary_is_delivered_when_the_kept_tail_carries_a_usage_anchor() {
    let _env = support::env_lock::env_lock();
    set_prepare_switch(true);
    let harness = harness_with_real_meter().await;
    harness.session.set_messages(vec![
        support::user_message("m1", &"long first message ".repeat(80)),
        anchored("m2", "reply to the first message", ANCHORED_INPUT_TOKENS),
        support::user_message("m3", "third"),
    ]);
    turn_start(&harness.root, "t1");
    settle().await;
    assert_eq!(
        harness.engine.generations().len(),
        1_usize,
        "the context is above the prepare level, so a summary is prepared"
    );

    let mut messages = session_messages(&harness.session);
    messages.push(anchored("m4", "reply to the third message", 190_000_u64));
    messages.push(support::user_message("m5", "fifth"));
    harness.session.set_messages(messages);

    let summary = request_auto(&harness.root).await.unwrap();
    assert_eq!(summary, format!("{SUMMARY_MARKER} generation=1"));
    assert_eq!(
        harness.engine.generations().len(),
        1_usize,
        "the prepared summary must be delivered without calling the engine again"
    );
    let ids: Vec<String> = session_messages(&harness.session)
        .into_iter()
        .map(|message| message.head().id.0.clone())
        .collect();
    assert_eq!(
        ids,
        ["compact-boundary-op", "compact-summary-op", "m4", "m5"]
    );
}
