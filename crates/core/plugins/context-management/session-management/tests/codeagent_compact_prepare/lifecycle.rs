//! compact-prepare 的作用域生命周期：轮次开始的准入条件、在途生成的失效、会话隔离与多轮复用。
//!
//! 用例经 `agent-runtime/loop.stage`、`session/next/closed` 与 `compact/completed` 事件和压缩
//! 主流程驱动预备插件，只从压缩引擎的调用记录与提交结果观察行为。

use super::*;
use codeagent_plugin_session_management::codeagent::event_envelope::envelope_for;

/// 另一个会话的标识：与主会话登记在同一个会话替身上，消息相同。
const OTHER_SESSION: &str = "other";

/// 登记另一个会话，使它也能读取消息与调用压缩。
fn register_other_session(harness: &Harness) {
    harness.session.register(&SessionId::from(OTHER_SESSION));
}

/// 发布指定会话的 `compact/completed`，原因为压缩完成。
fn emit_compaction_completed(root: &Context, session: &str) {
    root.emit::<CompactCompletedEvent>(envelope_for::<CompactCompletedEvent, _>(
        &SessionId::from(session),
        CompactCompletedArgs {
            operation_id: "other-operation".to_owned(),
            reason: CleanupReason::CompactCompleted,
            trigger: CompactTrigger::Auto,
            query_source: QuerySource("compact".to_owned()),
            revision: MessageRevision {
                revision_id: "2".to_owned(),
            },
        },
    ))
    .unwrap();
}

/// 发布指定会话的 `session/next/closed`。
fn emit_session_closed(root: &Context, session: &str) {
    root.emit::<SessionClosedEvent>(envelope_for::<SessionClosedEvent, _>(
        &SessionId::from(session),
        SessionClosedPayload {
            cwd: None,
            reason: SessionCloseReason::Other,
            parent_session_id: None,
            parent_type: None,
        },
    ))
    .unwrap();
}

/// SDV for 轮次开始准入：只有轮次开始阶段触发预生成，其余阶段不生成。
///
/// # Brief
/// 预备开关开启，token 数 140000；依次发布循环开始与轮次结束阶段的通知，断言 `generate_summary`
/// 调用 0 次；随后发布轮次开始阶段通知，断言调用 1 次。
#[tokio::test]
async fn only_turn_start_generates_a_summary() {
    let _env = support::env_lock::env_lock();
    set_prepare_switch(true);
    let harness = harness(140_000_u64).await;

    for stage in [LoopStage::LoopStart, LoopStage::TurnEnd] {
        turn_stage(&harness.root, "t1", stage);
    }
    settle().await;
    assert!(
        harness.engine.generations().is_empty(),
        "no stage other than TurnStart may generate: {:?}",
        harness.engine.generations()
    );

    turn_start(&harness.root, "t1");
    assert!(wait_for_generations(&harness.engine, 1_usize).await);
}

/// SDV for 轮次开始准入：通知里没有轮次标识时不生成摘要。
///
/// # Brief
/// 预备开关开启，token 数 140000；发布不带轮次标识的轮次开始阶段通知，断言 `generate_summary`
/// 调用 0 次；随后发布带轮次标识的通知，断言调用 1 次。
#[tokio::test]
async fn turn_start_without_a_turn_id_is_ignored() {
    let _env = support::env_lock::env_lock();
    set_prepare_switch(true);
    let harness = harness(140_000_u64).await;

    turn_start(&harness.root, "");
    settle().await;
    assert!(harness.engine.generations().is_empty());

    turn_start(&harness.root, "t1");
    assert!(wait_for_generations(&harness.engine, 1_usize).await);
}

/// SDV for 轮次开始准入：会话消息不足两条时不生成摘要。
///
/// # Brief
/// 预备开关开启，token 数 140000，会话只有 1 条消息；发布轮次开始阶段通知，断言
/// `generate_summary` 调用 0 次。
#[tokio::test]
async fn turn_start_with_a_single_message_does_not_generate() {
    let _env = support::env_lock::env_lock();
    set_prepare_switch(true);
    let harness = harness(140_000_u64).await;
    harness
        .session
        .set_messages(vec![support::user_message("m1", "only")]);

    turn_start(&harness.root, "t1");
    settle().await;

    assert!(harness.engine.generations().is_empty());
}

/// SDV for 轮次开始准入：会话读不到消息时不生成摘要。
///
/// # Brief
/// 预备开关开启，token 数 140000；对未登记的会话发布轮次开始阶段通知，断言 `generate_summary`
/// 调用 0 次。
#[tokio::test]
async fn turn_start_for_a_session_without_messages_does_not_generate() {
    let _env = support::env_lock::env_lock();
    set_prepare_switch(true);
    let harness = harness(140_000_u64).await;

    emit_stage(&harness.root, "unregistered", "t1", LoopStage::TurnStart);
    settle().await;

    assert!(harness.engine.generations().is_empty());
}

/// SDV for 在途失效：压缩完成后在途的后台生成被取消，随后的自动压缩不等待、直接回退。
///
/// # Brief
/// 让后台生成暂不返回，发布轮次开始；随后发布该会话的 `compact/completed`，断言被扣住的生成已
/// 随取消结束（放行信号无人接收）；再以触发来源为自动调用压缩，断言压缩在 5 秒内结束并提交，
/// 引擎共被调用 2 次，提交的是引擎新生成的摘要。
#[tokio::test]
async fn compaction_completed_cancels_the_inflight_generation() {
    let _env = support::env_lock::env_lock();
    set_prepare_switch(true);
    let harness = harness(140_000_u64).await;
    let release = harness.engine.hold_next_generation();
    turn_start(&harness.root, "t1");
    assert!(wait_for_generations(&harness.engine, 1_usize).await);

    emit_compaction_completed(&harness.root, SESSION);
    settle().await;
    assert!(
        release.send(()).is_err(),
        "the inflight generation must be cancelled"
    );

    let committed = tokio::time::timeout(Duration::from_secs(5), request_auto(&harness.root))
        .await
        .expect("there is no inflight generation left to wait for")
        .expect("the fallback compaction must commit");
    assert_eq!(harness.engine.generations().len(), 2_usize);
    assert_eq!(
        plain_summary(&committed),
        format!("{SUMMARY_MARKER} generation=2")
    );
}

/// SDV for 在途等待：等待在途生成期间会话关闭，压缩不再等待，回退到压缩引擎。
///
/// # Brief
/// 让后台生成暂不返回，发布轮次开始；以触发来源为自动调用压缩使其进入等待，断言 300 毫秒后
/// 压缩仍未结束；随后发布 `session/next/closed`，断言压缩请求在 5 秒内结束并提交，提交的是
/// 引擎新生成的摘要，引擎共被调用 2 次。
#[tokio::test]
async fn session_closed_during_the_inflight_wait_releases_the_compaction() {
    let _env = support::env_lock::env_lock();
    set_prepare_switch(true);
    let harness = harness(140_000_u64).await;
    let _withheld = harness.engine.hold_next_generation();
    turn_start(&harness.root, "t1");
    assert!(wait_for_generations(&harness.engine, 1_usize).await);
    let root = harness.root.clone();
    let asking = tokio::spawn(async move { request_auto(&root).await });
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(
        !asking.is_finished(),
        "the compaction must wait for the inflight generation"
    );

    emit_session_closed(&harness.root, SESSION);

    let committed = tokio::time::timeout(Duration::from_secs(5), asking)
        .await
        .expect("closing the session must release the waiting compaction")
        .unwrap()
        .expect("the fallback compaction must commit");
    assert_eq!(
        plain_summary(&committed),
        format!("{SUMMARY_MARKER} generation=2")
    );
    assert_eq!(harness.engine.generations().len(), 2_usize);
}

/// SDV for 会话隔离：一个会话的在途生成与压缩完成不影响另一个会话。
///
/// # Brief
/// 让后台生成暂不返回，主会话 `s` 发布轮次开始（生成在途）；另一个会话 `other` 以触发来源为自动
/// 调用压缩，断言它在 5 秒内结束（不等待 `s` 的生成）并因引擎失败而失败，引擎共被调用 2 次；
/// 随后恢复引擎并放行 `s` 的生成，断言 `s` 的自动压缩命中的是预备摘要，引擎调用次数仍为 2。
#[tokio::test]
async fn sessions_do_not_share_scopes_or_inflight_generations() {
    let _env = support::env_lock::env_lock();
    set_prepare_switch(true);
    let harness = harness(140_000_u64).await;
    register_other_session(&harness);
    let release = harness.engine.hold_next_generation();
    turn_start(&harness.root, "t1");
    assert!(wait_for_generations(&harness.engine, 1_usize).await);

    // `other` 没有预备作用域：没有在途生成可等待，直接由引擎生成。
    harness.engine.fail_generations();
    let other = tokio::time::timeout(
        Duration::from_secs(5),
        request_as(
            &harness.root,
            OTHER_SESSION,
            CompactTrigger::Auto,
            support::model_ref("model-a"),
        ),
    )
    .await;
    assert!(
        other.is_ok(),
        "a session without a scope must not wait for another session's generation"
    );
    assert!(other.unwrap().is_err(), "the engine fails on request");
    assert_eq!(harness.engine.generations().len(), 2_usize);

    // `other` 的压缩完成不清除 `s` 的作用域：放行后 `s` 交付预备摘要。
    harness.engine.succeed_generations();
    release.send(()).unwrap();
    let committed = request_auto(&harness.root)
        .await
        .expect("the prepared summary must be committed");
    assert_eq!(
        plain_summary(&committed),
        format!("{SUMMARY_MARKER} generation=1")
    );
    assert_eq!(harness.engine.generations().len(), 2_usize);
}

/// SDV for 会话隔离：其他会话的关闭与压缩完成不清除本会话的预备摘要。
///
/// # Brief
/// 预备摘要已就绪；发布另一个会话的 `session/next/closed` 与 `compact/completed`；再以触发来源
/// 为自动调用压缩，断言命中的是预备摘要，引擎只被预备生成调用过 1 次。
#[tokio::test]
async fn lifecycle_events_of_other_sessions_keep_the_prepared_summary() {
    let _env = support::env_lock::env_lock();
    set_prepare_switch(true);
    let harness = harness(140_000_u64).await;
    turn_start(&harness.root, "t1");
    settle().await;
    assert_eq!(harness.engine.generations().len(), 1_usize);

    emit_session_closed(&harness.root, OTHER_SESSION);
    emit_compaction_completed(&harness.root, OTHER_SESSION);

    let committed = request_auto(&harness.root)
        .await
        .expect("the prepared summary must be committed");
    assert_eq!(
        plain_summary(&committed),
        format!("{SUMMARY_MARKER} generation=1")
    );
    assert_eq!(harness.engine.generations().len(), 1_usize);
}

/// SDV for 生成中止：后台生成被中止时不进入冷却，同一前缀可以立即重新预生成。
///
/// # Brief
/// 让摘要生成返回中止，发布轮次开始，断言引擎被调用 1 次；恢复引擎后对同一批消息再次发布轮次
/// 开始，断言引擎再被调用 1 次；随后以触发来源为自动调用压缩，断言提交的是第 2 次生成的摘要，
/// 引擎调用次数仍为 2。
#[tokio::test]
async fn aborted_generation_does_not_enter_cooldown() {
    let _env = support::env_lock::env_lock();
    set_prepare_switch(true);
    let harness = harness(140_000_u64).await;
    harness.engine.abort_generations();
    turn_start(&harness.root, "t1");
    assert!(wait_for_generations(&harness.engine, 1_usize).await);
    settle().await;

    harness.engine.succeed_generations();
    turn_start(&harness.root, "t2");
    assert!(wait_for_generations(&harness.engine, 2_usize).await);

    let committed = request_auto(&harness.root)
        .await
        .expect("the regenerated summary must be committed");
    assert_eq!(
        plain_summary(&committed),
        format!("{SUMMARY_MARKER} generation=2")
    );
    assert_eq!(harness.engine.generations().len(), 2_usize);
}

/// SDV for 多轮复用：预备摘要交付后进入冷却，冷却结束后压缩后的新前缀在下一轮开始重新
/// 预生成并被再次交付。
///
/// # Brief
/// 预备开关开启，token 数 140000，冷却时长 300 毫秒；轮次开始后以触发来源为自动调用压缩，
/// 断言命中的是第 1 次生成的摘要，会话只剩边界与摘要两条消息；压缩完成后随即进入冷却：
/// 发布轮次开始，断言引擎没有被再次调用；等待 600 毫秒后再次发布轮次开始，断言引擎再被
/// 调用 1 次（重新预生成）；再次调用压缩，断言命中的是第 2 次生成的摘要，引擎调用次数仍为 2。
#[tokio::test]
async fn prepared_summary_is_regenerated_after_each_delivery() {
    let _env = support::env_lock::env_lock();
    set_prepare_switch(true);
    let _cooldown = ScopedEnv::set(&[("CODEAGENT3_PREPARED_COMPACTION_COOLDOWN_MS", "300")]);
    let harness = harness(140_000_u64).await;
    turn_start(&harness.root, "t1");
    settle().await;

    let first = request_auto(&harness.root)
        .await
        .expect("the first prepared summary must be committed");
    assert_eq!(
        plain_summary(&first),
        format!("{SUMMARY_MARKER} generation=1")
    );
    assert_eq!(session_messages(&harness.session).len(), 2_usize);

    turn_start(&harness.root, "t2");
    settle().await;
    assert_eq!(
        harness.engine.generations().len(),
        1_usize,
        "no generation is started during the cooldown after a compaction"
    );

    tokio::time::sleep(Duration::from_millis(600)).await;
    turn_start(&harness.root, "t3");
    assert!(wait_for_generations(&harness.engine, 2_usize).await);
    settle().await;

    let second = request_auto(&harness.root)
        .await
        .expect("the second prepared summary must be committed");
    assert_eq!(
        plain_summary(&second),
        format!("{SUMMARY_MARKER} generation=2")
    );
    assert_eq!(harness.engine.generations().len(), 2_usize);
}
