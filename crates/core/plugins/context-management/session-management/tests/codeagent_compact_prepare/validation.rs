//! compact-prepare 的 `pre/compact` 校验链：经压缩主流程观察各未命中原因下的回退。
//!
//! 每个用例先让预备摘要就绪，再改变交付时的某一项输入，以触发来源为自动调用压缩；未命中时
//! 断言压缩回退到压缩引擎（引擎再被调用 1 次），且提交的是引擎生成的摘要而不是预备摘要。

use super::*;

/// 预备摘要已就绪的夹具：轮次开始后后台生成调用过引擎 1 次。
async fn prepared() -> Harness {
    let harness = harness(140_000_u64).await;
    turn_start(&harness.root, "t1");
    settle().await;
    assert_eq!(
        harness.engine.generations().len(),
        1_usize,
        "the prepared summary must be ready"
    );
    harness
}

/// 断言压缩回退到了压缩引擎：引擎共被调用 `generation` 次，提交的是第 `generation` 次生成的摘要。
fn assert_engine_summary(harness: &Harness, committed: &str, generation: usize) {
    assert_eq!(harness.engine.generations().len(), generation);
    assert_eq!(
        plain_summary(committed),
        format!("{SUMMARY_MARKER} generation={generation}")
    );
}

/// 预备摘要就绪后把会话消息整体替换为 `messages`，再以触发来源为自动调用压缩；断言压缩回退。
async fn assert_falls_back_with_messages(messages: Vec<Message>) {
    let harness = prepared().await;
    harness.session.set_messages(messages);

    let committed = request_auto(&harness.root)
        .await
        .expect("the fallback compaction must commit");

    assert_engine_summary(&harness, &committed, 2_usize);
}

/// SDV for 模型一致性：压缩使用的模型与预生成时不同，不交付预备摘要。
///
/// # Brief
/// 预备摘要就绪（预生成时的模型为 `model-a`）；以触发来源为自动、模型 `model-b` 调用压缩，断言
/// 压缩回退到压缩引擎，引擎共被调用 2 次，提交的是引擎生成的摘要。
#[tokio::test]
async fn changed_model_falls_back_to_the_engine() {
    let _env = support::env_lock::env_lock();
    set_prepare_switch(true);
    let harness = prepared().await;

    let committed = request_as(
        &harness.root,
        SESSION,
        CompactTrigger::Auto,
        support::model_ref("model-b"),
    )
    .await
    .expect("the fallback compaction must commit");

    assert_engine_summary(&harness, &committed, 2_usize);
}

/// SDV for 锚点校验：锚点消息已不在会话里，不交付预备摘要。
///
/// # Brief
/// 预备摘要就绪（锚点为第 2 条消息）；会话回退到第 1 条消息后用户重新提问（第 2 条消息换成
/// 新消息），再以触发来源为自动调用压缩，断言压缩回退到压缩引擎，引擎共被调用 2 次，提交的
/// 是引擎生成的摘要。
#[tokio::test]
async fn missing_anchor_falls_back_to_the_engine() {
    let _env = support::env_lock::env_lock();
    set_prepare_switch(true);

    assert_falls_back_with_messages(vec![
        support::user_message("m1", "first"),
        support::user_message("m4", "asked again after the rewind"),
    ])
    .await;
}

/// SDV for 锚点校验：锚点消息还在但位置与预生成时不同，不交付预备摘要。
///
/// # Brief
/// 预备摘要就绪（锚点为第 2 条消息）；回退删除锚点之前的第 1 条消息，之后在末尾追加 1 条消息，
/// 再以触发来源为自动调用压缩，断言压缩回退到压缩引擎，引擎共被调用 2 次，提交的是引擎生成
/// 的摘要。
#[tokio::test]
async fn moved_anchor_falls_back_to_the_engine() {
    let _env = support::env_lock::env_lock();
    set_prepare_switch(true);

    assert_falls_back_with_messages(vec![
        support::user_message("m2", "second"),
        support::user_message("m3", "appended after the rewind"),
    ])
    .await;
}

/// SDV for 压缩边界一致性：最后一个压缩边界与预生成时不同，不交付预备摘要。
///
/// # Brief
/// 预备摘要就绪（预生成时会话里没有压缩边界，锚点为第 2 条消息）；锚点之前出现一条压缩边界
/// （第 1 条消息被替换为边界，锚点位置不变），再以触发来源为自动调用压缩，断言压缩回退到
/// 压缩引擎，引擎共被调用 2 次，提交的是引擎生成的摘要。
#[tokio::test]
async fn changed_boundary_falls_back_to_the_engine() {
    let _env = support::env_lock::env_lock();
    set_prepare_switch(true);

    assert_falls_back_with_messages(vec![
        support::compact_boundary("compact-boundary-earlier"),
        support::user_message("m2", "second"),
    ])
    .await;
}

/// SDV for 收益性校验：压缩后的 token 数不小于当前上下文的 token 数时，不交付预备摘要。
///
/// # Brief
/// 预备摘要就绪；把计量服务报告的当前上下文 token 数改为 10（小于压缩后消息列表的估算值），再以
/// 触发来源为自动调用压缩，断言压缩回退到压缩引擎，引擎共被调用 2 次，提交的是引擎生成的摘要。
#[tokio::test]
async fn insufficient_savings_fall_back_to_the_engine() {
    let _env = support::env_lock::env_lock();
    set_prepare_switch(true);
    let harness = prepared().await;
    harness
        .meter
        .as_ref()
        .expect("the meter is mounted")
        .set_tokens(10_u64);

    let committed = request_auto(&harness.root)
        .await
        .expect("the fallback compaction must commit");

    assert_engine_summary(&harness, &committed, 2_usize);
}

/// SDV for 收益性校验：交付时计量失败，不交付预备摘要。
///
/// # Brief
/// 预备摘要就绪；让计量服务失败后以触发来源为自动调用压缩，断言压缩回退到压缩引擎，引擎共被
/// 调用 2 次，提交的是引擎生成的摘要。
#[tokio::test]
async fn token_meter_failure_at_delivery_falls_back_to_the_engine() {
    let _env = support::env_lock::env_lock();
    set_prepare_switch(true);
    let harness = prepared().await;
    harness.meter.as_ref().expect("the meter is mounted").fail();

    let committed = request_auto(&harness.root)
        .await
        .expect("the fallback compaction must commit");

    assert_engine_summary(&harness, &committed, 2_usize);
}

/// SDV for 触发来源：手动与响应式触发的压缩不使用预备摘要。
///
/// # Brief
/// 对触发来源手动与响应式各建一个夹具，预备摘要就绪后以该触发来源调用压缩，断言两次压缩都
/// 回退到压缩引擎（引擎各共被调用 2 次），提交的是引擎生成的摘要。
#[tokio::test]
async fn manual_and_reactive_triggers_do_not_use_the_prepared_summary() {
    let _env = support::env_lock::env_lock();
    set_prepare_switch(true);

    for trigger in [CompactTrigger::Manual, CompactTrigger::Reactive] {
        let harness = prepared().await;
        let committed = request_as(
            &harness.root,
            SESSION,
            trigger,
            support::model_ref("model-a"),
        )
        .await
        .expect("the fallback compaction must commit");

        assert_engine_summary(&harness, &committed, 2_usize);
    }
}

/// SDV for 保留尾段：预备摘要命中后，锚点之后的消息原样保留。
///
/// # Brief
/// 预备摘要就绪（锚点为第 2 条消息）；在锚点之后追加第 3 条消息，再以触发来源为自动调用压缩，
/// 断言命中的是预备摘要（引擎只被调用 1 次），会话里的消息依次为压缩边界、摘要消息与追加的
/// 第 3 条消息。
#[tokio::test]
async fn prepared_hit_keeps_the_messages_after_the_anchor() {
    let _env = support::env_lock::env_lock();
    set_prepare_switch(true);
    let harness = prepared().await;
    let mut appended = session_messages(&harness.session);
    appended.push(support::user_message("m3", "appended after the anchor"));
    harness.session.set_messages(appended);

    let committed = request_auto(&harness.root)
        .await
        .expect("the prepared summary must be committed");

    assert_eq!(
        plain_summary(&committed),
        format!("{SUMMARY_MARKER} generation=1")
    );
    assert_eq!(harness.engine.generations().len(), 1_usize);
    let ids: Vec<String> = session_messages(&harness.session)
        .into_iter()
        .map(|message| message.head().id.0.clone())
        .collect();
    assert_eq!(ids, ["compact-boundary-op", "compact-summary-op", "m3"]);
}
