//! compact-prepare 与 compact-auto 的接续：轮次开始前由自动压缩触发的压缩直接使用预备摘要。
//!
//! 压缩主流程、自动压缩与预备插件同时挂载，用例只发布轮次事件、驱动轮次开始前的生命周期，
//! 从压缩引擎的调用记录与会话消息观察结果。

use super::*;
use agent_runtime_contracts::execution_and_scheduling::{LoopPayload, UsageSummary};
use agent_runtime_contracts::services::execution_and_scheduling::events::LoopLifecycleWaterfall;
use agent_runtime_contracts::services::execution_and_scheduling::{
    LoopLifecycleHook, LoopLifecycleStage,
};
use codeagent_plugin_session_management::codeagent::compact_auto::config::AutoCompactConfig;
use codeagent_plugin_session_management::plugin::codeagent::compact_auto::CompactAutoPlugin;
use context_management_contracts::session_management::compact::{
    CompactionDelta, CompactionEndReason, CompactionEnded, CompactionStarted,
};
use context_management_contracts::session_management::service::compact::{
    CompactionDeltaEvent, CompactionEndedEvent, CompactionStartedEvent,
};
use std::sync::atomic::{AtomicBool, Ordering};

/// 窗口 200000 下的自动压缩阈值：窗口的 90%。
const AUTO_COMPACT_THRESHOLD: u64 = 180_000;

/// 自动压缩全开、不带任何覆写的进程级配置。
fn auto_compact_config() -> AutoCompactConfig {
    AutoCompactConfig {
        auto_enabled: true,
        disabled: false,
        auto_compact_thrd: None,
        pct_override: None,
        window_override: None,
        blocking_limit_override: None,
    }
}

/// 主流程、预备插件与自动压缩插件同时挂载，token 数为 140000（达到预备档位，未达到自动压缩
/// 阈值）。
async fn pipeline() -> Harness {
    let harness = harness(140_000_u64).await;
    harness
        .root
        .plugin(CompactAutoPlugin, auto_compact_config())
        .await
        .unwrap();
    harness
}

/// agent loop 在轮次开始前等待的生命周期 waterfall；返回链尾（随后的上下文装配）是否已执行。
async fn before_turn_start(root: &Context) -> bool {
    let reached_tail = Arc::new(AtomicBool::new(false));
    let mark = Arc::clone(&reached_tail);
    let hook = LoopLifecycleHook {
        session_id: SessionId::from(SESSION),
        run_id: RunId::new("r"),
        turn_id: Some(TurnId::new("t2")),
        stage: LoopLifecycleStage::BeforeTurnStart,
        payload: LoopPayload::default(),
        // 用量字段不在本用例的关注点内，给中性值。
        run_usage: UsageSummary::default(),
        turn_usage: None,
    };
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

/// 会话里摘要消息的正文（去掉固定前缀）；没有摘要消息时为空。
fn committed_summary(session: &support::FakeSession) -> Option<String> {
    let messages = session.messages_snapshot();
    let text = match messages.get(1)?.blocks().first()? {
        MessageBlock::Text { text } => text,
        _ => return None,
    };
    Some(plain_summary(text).to_owned())
}

/// 一次自动压缩对外发布的过程事件：开始、整段摘要的增量、结束。
#[derive(Default)]
struct Published {
    started: Mutex<Vec<CompactionStarted>>,
    deltas: Mutex<Vec<CompactionDelta>>,
    ended: Mutex<Vec<CompactionEnded>>,
}

/// 挂上压缩开始、增量与结束事件的观察监听。
async fn mount_published(root: &Context) -> Arc<Published> {
    let published = Arc::new(Published::default());
    let capture = Arc::clone(&published);
    root.plugin(
        FunctionPlugin::new(
            "test.compaction-events",
            move |run: PluginRunContext, _: Arc<()>| {
                let capture = Arc::clone(&capture);
                async move {
                    run.on(Listener::<CompactionStartedEvent>::observer({
                        let capture = Arc::clone(&capture);
                        move |_, args| {
                            capture.started.lock().unwrap().push(args.properties);
                            async { Ok(()) }
                        }
                    })
                    .options(ListenerOptions::global()))?;
                    run.on(Listener::<CompactionDeltaEvent>::observer({
                        let capture = Arc::clone(&capture);
                        move |_, args| {
                            capture.deltas.lock().unwrap().push(args.properties);
                            async { Ok(()) }
                        }
                    })
                    .options(ListenerOptions::global()))?;
                    run.on(Listener::<CompactionEndedEvent>::observer({
                        let capture = Arc::clone(&capture);
                        move |_, args| {
                            capture.ended.lock().unwrap().push(args.properties);
                            async { Ok(()) }
                        }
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
    published
}

/// SDV for 自动压缩接续：未达到自动压缩阈值时轮次开始前不压缩，预备摘要留到之后的压缩使用。
///
/// # Brief
/// 预备开关开启，token 数 140000（达到预备档位 135000，低于自动压缩阈值 180000）；发布轮次开始
/// 使预备摘要就绪，驱动轮次开始前的生命周期，断言轮次被放行、会话消息不变；把 token 数改为
/// 190000 后再次驱动，断言命中的是预备摘要，引擎只被预备生成调用过 1 次，并且照常发布开始、
/// 增量、结束与完成通知。
#[tokio::test]
async fn auto_compaction_uses_the_prepared_summary_once_the_threshold_is_reached() {
    let _env = support::env_lock::env_lock();
    set_prepare_switch(true);
    let harness = pipeline().await;
    let published = mount_published(&harness.root).await;
    let completed = mount_completed_counter(&harness.root).await;
    turn_start(&harness.root, "t1");
    settle().await;
    assert_eq!(harness.engine.generations().len(), 1_usize);

    assert!(
        before_turn_start(&harness.root).await,
        "the turn must be released without a compaction"
    );
    assert_eq!(session_messages(&harness.session).len(), 2_usize);
    assert_eq!(
        session_messages(&harness.session)[1].head().id.0,
        "m2",
        "below the threshold the session must stay untouched"
    );

    harness
        .meter
        .as_ref()
        .expect("the meter is mounted")
        .set_tokens(AUTO_COMPACT_THRESHOLD + 10_000_u64);
    assert!(
        before_turn_start(&harness.root).await,
        "the turn must be released after the compaction"
    );

    assert_eq!(
        harness.engine.generations().len(),
        1_usize,
        "the auto compaction must deliver the prepared summary without calling the engine"
    );
    assert_eq!(
        committed_summary(&harness.session).as_deref(),
        Some(format!("{SUMMARY_MARKER} generation=1").as_str())
    );

    // 命中预备摘要只省掉压缩引擎的调用：对外的事件与引擎生成时相同。
    let started = published.started.lock().unwrap();
    let deltas = published.deltas.lock().unwrap();
    let ended = published.ended.lock().unwrap();
    let summary = format!("{SUMMARY_MARKER} generation=1");
    assert_eq!(ended.len(), 1_usize, "one ended event per compaction");
    assert_eq!(ended[0].reason, CompactionEndReason::Auto);
    assert_eq!(ended[0].error, None);
    assert_eq!(
        ended[0].summary_text.as_deref().map(plain_summary),
        Some(summary.as_str())
    );
    assert!(!started.is_empty(), "the compaction must be announced");
    assert!(started.iter().all(|event| {
        event.trigger == CompactTrigger::Auto && event.operation_id == ended[0].operation_id
    }));
    assert_eq!(deltas.len(), 1_usize, "the whole summary is one delta");
    assert_eq!(deltas[0].operation_id, ended[0].operation_id);
    assert_eq!(plain_summary(&deltas[0].text), summary);
    let completed = completed.lock().unwrap();
    assert_eq!(completed.len(), 1_usize);
    assert_eq!(completed[0].reason, CleanupReason::CompactCompleted);
}

/// SDV for 自动压缩接续：没有预备摘要可用时，轮次开始前的自动压缩由压缩引擎生成摘要。
///
/// # Brief
/// 预备开关开启，token 数 190000；不发布轮次开始（没有预备摘要），驱动轮次开始前的生命周期，
/// 断言轮次被放行，压缩引擎被调用 1 次，会话里写入的是引擎生成的摘要。
#[tokio::test]
async fn auto_compaction_without_a_prepared_summary_calls_the_engine() {
    let _env = support::env_lock::env_lock();
    set_prepare_switch(true);
    let harness = pipeline().await;
    harness
        .meter
        .as_ref()
        .expect("the meter is mounted")
        .set_tokens(AUTO_COMPACT_THRESHOLD + 10_000_u64);

    assert!(
        before_turn_start(&harness.root).await,
        "the turn must be released after the compaction"
    );

    assert_eq!(harness.engine.generations().len(), 1_usize);
    assert_eq!(
        committed_summary(&harness.session).as_deref(),
        Some(format!("{SUMMARY_MARKER} generation=1").as_str())
    );
}
