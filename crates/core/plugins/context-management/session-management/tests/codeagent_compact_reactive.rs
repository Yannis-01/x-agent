//! compact-reactive 的 Cordis 适配：超限续推询问触发「裁剪 → 压缩」的恢复，以及仅响应式模式
//! 接管手动压缩。
//!
// 上游 413 要经模型侧归类为上下文超限（`ContextLimitExceeded`）才会到达这里；不带超限错误码的
// 413 目前被归为 `RequestPayloadTooLarge`，不会触发响应式压缩，由模型侧补齐识别。

mod support;

#[path = "codeagent_compact_reactive/harness.rs"]
mod harness;

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use agent_runtime_contracts::execution_and_scheduling::{
    LoopErrorReason, LoopOutcome, Phase, PhaseResult,
};
use agent_runtime_contracts::services::execution_and_scheduling::LoopStage;
use agent_runtime_contracts::services::execution_and_scheduling::events::LoopContinuationWaterfall;
use codeagent_plugin_session_management::codeagent::compact_reactive::TRIMMED_RESULT_PLACEHOLDER;
use codeagent_plugin_session_management::codeagent::event_envelope::envelope_for;
use context_management_contracts::session::service::SessionClosedEvent;
use context_management_contracts::session::{MessageId, SessionCloseReason, SessionClosedPayload};
use context_management_contracts::session_management::compact::{
    CompactDirection, CompactTrigger, CompactionEndReason,
};
use core_contracts::SessionId;

use harness::*;

/// SDV for 超限恢复的主路径：先裁剪一段工具结果，再压缩最后一轮之前的内容，然后重试。
///
/// # Brief
/// 会话末尾一轮是 `t5`，压缩成功：断言回答为继续重试；压缩请求 1 次、方向为 `UpTo`、
/// 分界是最后一轮的助手消息；请求发起时已有 1 条结果换成占位文本（`t0`）；压缩后最后
/// 一轮的助手消息与工具结果原样保留。
#[tokio::test]
async fn over_limit_trims_then_compacts_before_the_last_round_and_retries() {
    let harness = huge_harness(&[FakeResult::Success]).await;

    let answer = run_ask(&harness.root, downstream()).await;

    assert_eq!(answer, retry());
    let requests = harness.compact.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].direction, Some(CompactDirection::UpTo));
    assert_eq!(requests[0].message_id, Some(MessageId("t5".to_owned())));
    assert_eq!(requests[0].trimmed_results, 1);
    let ids = message_ids(&harness.session.messages_snapshot());
    assert_eq!(ids.len(), 3);
    assert_eq!(&ids[1..], ["t5", "t5-result"]);
    assert_eq!(
        trimmed_results(&harness.session.messages_snapshot()[1..]),
        0
    );
}

/// SDV for 压缩失败就再裁一段：第二次压缩之前又换掉一条结果，成功后重试。
///
/// # Brief
/// 脚本为「摘要请求超限、成功」：断言回答为继续重试；压缩请求 2 次，都只压缩最后一轮之前
/// 的内容；第二次请求发起时已有 2 条结果换成占位文本（`t0`、`t1`）。
#[tokio::test]
async fn failed_compaction_trims_another_slice_and_compacts_again() {
    let harness = huge_harness(&[FakeResult::TooLarge, FakeResult::Success]).await;

    let answer = run_ask(&harness.root, downstream()).await;

    assert_eq!(answer, retry());
    let requests = harness.compact.requests();
    assert_eq!(requests.len(), 2);
    assert!(
        requests
            .iter()
            .all(|request| request.message_id == Some(MessageId("t5".to_owned())))
    );
    assert_eq!(
        requests
            .iter()
            .map(|request| request.trimmed_results)
            .collect::<Vec<_>>(),
        vec![1, 2]
    );
}

/// SDV for 裁剪最多三次：三次裁剪后仍压缩不了，最后把整个会话一起压缩再重试。
///
/// # Brief
/// 脚本为「超限、超限、超限、成功」：断言回答为继续重试；压缩请求 4 次，前三次只压缩最后
/// 一轮之前的内容，且发起时已换成占位文本的结果依次为 1、2、3 条；第四次不带范围（整个会话），
/// 之后会话里只剩一条摘要。
#[tokio::test]
async fn three_failed_trims_lead_to_a_whole_session_compaction() {
    let harness = huge_harness(&[
        FakeResult::TooLarge,
        FakeResult::TooLarge,
        FakeResult::TooLarge,
        FakeResult::Success,
    ])
    .await;

    let answer = run_ask(&harness.root, downstream()).await;

    assert_eq!(answer, retry());
    let requests = harness.compact.requests();
    assert_eq!(requests.len(), MAX_TRIM_STEPS + 1);
    assert!(
        requests[..MAX_TRIM_STEPS]
            .iter()
            .all(|request| request.direction == Some(CompactDirection::UpTo))
    );
    assert_eq!(
        requests
            .iter()
            .map(|request| request.trimmed_results)
            .collect::<Vec<_>>(),
        vec![1, 2, 3, 3]
    );
    assert_eq!(requests[MAX_TRIM_STEPS].direction, None);
    assert_eq!(requests[MAX_TRIM_STEPS].message_id, None);
    assert_eq!(harness.session.messages_snapshot().len(), 1);
}

/// SDV for 压缩是必要步骤：没有可裁剪的结果时仍然压缩，不会只裁剪不压缩。
///
/// # Brief
/// 会话只有 4 条用户消息、没有工具结果：断言回答为继续重试，压缩请求 1 次，分界是最后的
/// 用户提问。
#[tokio::test]
async fn compaction_runs_even_when_nothing_can_be_trimmed() {
    let harness = plain_harness(4, &[FakeResult::Success]).await;

    let answer = run_ask(&harness.root, downstream()).await;

    assert_eq!(answer, retry());
    let requests = harness.compact.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].message_id, Some(MessageId("m3".to_owned())));
}

/// SDV for 没有只靠裁剪的重试：每次压缩都失败时不重试，回答与下游决定相同。
///
/// # Brief
/// 脚本为四次「超限」：断言回答与下游决定相同，压缩请求 4 次（三次裁剪后的压缩与一次
/// 整会话压缩）。
#[tokio::test]
async fn no_retry_when_every_compaction_fails() {
    let harness = huge_harness(&[FakeResult::TooLarge]).await;

    let answer = run_ask(&harness.root, downstream()).await;

    assert_eq!(answer, downstream());
    assert_eq!(harness.compact.requests().len(), MAX_TRIM_STEPS + 1);
}

/// SDV for 用户中止：压缩被中止时立即停止，不再裁剪或压缩。
///
/// # Brief
/// 脚本为「中止」：断言回答与下游决定相同，压缩请求 1 次。
#[tokio::test]
async fn aborted_compaction_stops_the_recovery() {
    let harness = huge_harness(&[FakeResult::Aborted]).await;

    let answer = run_ask(&harness.root, downstream()).await;

    assert_eq!(answer, downstream());
    assert_eq!(harness.compact.requests().len(), 1);
}

/// SDV for 压缩没有让会话变小：当作没有成功，再裁一段后重新压缩。
///
/// # Brief
/// 脚本为「提交但没有变小、成功」：断言回答为继续重试，压缩请求 2 次。
#[tokio::test]
async fn compaction_without_shrink_moves_on_to_the_next_slice() {
    let harness = huge_harness(&[FakeResult::NoShrink, FakeResult::Success]).await;

    let answer = run_ask(&harness.root, downstream()).await;

    assert_eq!(answer, retry());
    assert_eq!(harness.compact.requests().len(), 2);
}

/// SDV for 整会话压缩也没有让会话变小：没有可再压缩的内容，回答与下游决定相同。
///
/// # Brief
/// 会话没有工具结果，脚本为两次「提交但没有变小」：断言回答与下游决定相同，压缩请求
/// 2 次，第二次不带范围。
#[tokio::test]
async fn whole_session_compaction_without_shrink_ends_the_recovery() {
    let harness = plain_harness(4, &[FakeResult::NoShrink]).await;

    let answer = run_ask(&harness.root, downstream()).await;

    assert_eq!(answer, downstream());
    let requests = harness.compact.requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[1].direction, None);
}

/// SDV for 图片结果也裁：最后一轮以前的图片结果整条换成占位文本，最近两组与最后一轮保持原文。
///
/// # Brief
/// 历史里有一轮图片结果、三轮超大结果，再是最后一轮，压缩都不提交：断言第一次裁剪把图片
/// 结果与它之后的一条超大结果换成占位文本（图片结果单独不足以达到预算），更近的两组结果
/// 与最后一轮保持原文。
#[tokio::test]
async fn image_results_in_history_are_replaced_by_the_placeholder() {
    let mut session = vec![support::user_message("u0", "第一问")];
    session.extend(image_round("t0"));
    for id in ["t1", "t2", "t3"] {
        session.extend(round(id, HUGE_RESULT));
    }
    session.push(support::user_message("u1", "第二问"));
    session.extend(round("t4", HUGE_RESULT));
    let harness = mount(session, &[FakeResult::TooLarge], true).await;

    let answer = run_ask(&harness.root, downstream()).await;

    assert_eq!(answer, downstream());
    let messages = harness.session.messages_snapshot();
    assert_eq!(
        message_ids(&messages)[2..12],
        [
            "t0-result",
            "t1",
            "t1-result",
            "t2",
            "t2-result",
            "t3",
            "t3-result",
            "u1",
            "t4",
            "t4-result",
        ]
    );
    let placeholder = [TRIMMED_RESULT_PLACEHOLDER.to_owned()];
    assert_eq!(tool_results(&messages[2..3]), placeholder);
    assert_eq!(tool_results(&messages[4..5]), placeholder);
    assert!(tool_results(&messages[6..7])[0].starts_with("xxxx"));
    assert!(tool_results(&messages[11..12])[0].starts_with("xxxx"));
}

/// SDV for 其他错误：错误原因不是上下文超限时不压缩，回答与下游决定相同。
#[tokio::test]
async fn other_error_does_not_request_compaction() {
    let harness = plain_harness(2, &[FakeResult::Success]).await;
    let answer = harness
        .root
        .waterfall::<LoopContinuationWaterfall, _, _>(
            ask("t1", Some(LoopErrorReason::HandlerFailed)),
            |_| async move { Ok(downstream()) },
        )
        .await
        .unwrap();

    assert!(harness.compact.requests().is_empty());
    assert_eq!(answer, downstream());
}

/// SDV for 消息太少：会话只有一条消息时没有可压缩的内容，不发布任何压缩事件。
#[tokio::test]
async fn too_few_messages_does_not_request_compaction() {
    let harness = plain_harness(1, &[FakeResult::Success]).await;

    let answer = run_ask(&harness.root, downstream()).await;

    assert!(harness.compact.requests().is_empty());
    assert!(harness.started.lock().unwrap().is_empty());
    assert!(harness.deltas.lock().unwrap().is_empty());
    assert!(harness.ended.lock().unwrap().is_empty());
    assert_eq!(answer, downstream());
}

/// SDV for 模型未知：解析不到模型时无法压缩，回答与下游决定相同。
#[tokio::test]
async fn missing_model_ends_the_run_without_compaction() {
    let harness = mount(huge_session(), &[FakeResult::Success], false).await;

    let answer = run_ask(&harness.root, downstream()).await;

    assert!(harness.compact.requests().is_empty());
    assert_eq!(answer, downstream());
}

/// SDV for 并发询问：同一会话同时到达的两个询问只触发一次压缩。
///
/// # Brief
/// 压缩服务暂挂时并发发布两个询问：断言压缩请求 1 次，一个回答继续重试，另一个原样返回
/// 下游决定。
#[tokio::test]
async fn concurrent_asks_trigger_only_one_compaction() {
    let harness = huge_harness(&[FakeResult::Success]).await;
    let (release, gate) = tokio::sync::oneshot::channel();
    *harness.compact.gate.lock().unwrap() = Some(gate);

    let first_root = harness.root.clone();
    let second_root = harness.root.clone();
    let first = tokio::spawn(async move { run_ask(&first_root, downstream()).await });
    let second = tokio::spawn(async move { run_ask(&second_root, downstream()).await });
    // 压缩请求登记后再放行：此前压缩服务一直暂挂。
    let deadline = Instant::now() + Duration::from_secs(5);
    while harness.compact.requests().is_empty() {
        assert!(
            Instant::now() < deadline,
            "the first ask must request a compaction"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    release.send(()).unwrap();
    let first = first.await.unwrap();
    let second = second.await.unwrap();

    assert_eq!(harness.compact.requests().len(), 1);
    assert_ne!(first, second);
    assert!(
        first == retry() || second == retry(),
        "one ask must answer the retry"
    );
    assert!(
        first == downstream() || second == downstream(),
        "one ask must return the downstream decision"
    );
}

/// SDV for 轮次结束不清理：单轮 `Finalized` 之后，再次超限仍走完整的恢复流程。
///
/// # Brief
/// 第一次询问成功压缩后，最后一轮之前只剩一条摘要：断言第二次询问仍以压缩重试，但
/// 「最后一轮之前」的压缩不会让会话变小，于是把最后一轮也纳入压缩，压缩请求共 3 次。
#[tokio::test]
async fn finalized_stage_keeps_the_state_so_recovery_continues() {
    let harness = plain_harness(2, &[FakeResult::Success]).await;

    run_ask(&harness.root, downstream()).await;
    emit_stage(
        &harness.root,
        LoopStage::Finalized {
            finalize_complete: true,
            succeeded: true,
            stop_reason: None,
        },
    );
    let second = run_ask(&harness.root, downstream()).await;

    assert_eq!(second, retry());
    let requests = harness.compact.requests();
    assert_eq!(requests.len(), 3);
    assert_eq!(requests[2].direction, None);
}

/// SDV for 运行结束清理：`LoopEnd` 之后新的运行仍能触发压缩。
#[tokio::test]
async fn loop_end_clears_the_state_so_a_new_run_can_compact_again() {
    let harness = plain_harness(2, &[FakeResult::Success]).await;

    run_ask(&harness.root, downstream()).await;
    emit_stage(
        &harness.root,
        LoopStage::LoopEnd {
            outcome: LoopOutcome::Completed,
            stop_reason: None,
            turn_count: 1,
        },
    );
    harness.session.set_messages(messages(2));
    let second = run_ask(&harness.root, downstream()).await;

    assert_eq!(second, retry());
    assert_eq!(harness.compact.requests().len(), 2);
}

/// SDV for 成功的模型请求：之后的超限仍会压缩。
#[tokio::test]
async fn successful_model_request_keeps_recovery_available() {
    let harness = plain_harness(2, &[FakeResult::Success]).await;

    run_ask(&harness.root, downstream()).await;
    emit_stage(
        &harness.root,
        LoopStage::After {
            phase: Phase::ModelRequest,
            result: PhaseResult::Completed,
            skipped: None,
            error: None,
            tool_call_count: None,
        },
    );
    harness.session.set_messages(messages(2));
    let second = run_ask(&harness.root, downstream()).await;

    assert_eq!(second, retry());
    assert_eq!(harness.compact.requests().len(), 2);
}

/// SDV for 会话关闭清理：发布 `session.closed` 后，同一会话再次超限仍会压缩。
#[tokio::test]
async fn session_closed_clears_the_state_for_a_later_over_limit() {
    let harness = plain_harness(2, &[FakeResult::Success]).await;

    run_ask(&harness.root, downstream()).await;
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
    harness.session.set_messages(messages(2));
    let second = run_ask(&harness.root, downstream()).await;

    assert_eq!(second, retry());
    assert_eq!(harness.compact.requests().len(), 2);
}

/// SDV for 压缩成功的事件：开始、摘要增量、结束各发布一条且操作标识相同。
#[tokio::test]
async fn successful_reactive_compaction_publishes_started_delta_ended_once() {
    let harness = plain_harness(2, &[FakeResult::Success]).await;

    run_ask(&harness.root, downstream()).await;

    let started = harness.started.lock().unwrap();
    let deltas = harness.deltas.lock().unwrap();
    let ended = harness.ended.lock().unwrap();
    assert_eq!(started.len(), 1);
    assert_eq!(started[0].trigger, CompactTrigger::Reactive);
    assert_eq!(deltas.len(), 1);
    assert_eq!(deltas[0].text, SUMMARY_MARKER);
    assert_eq!(ended.len(), 1);
    assert_eq!(ended[0].trigger, CompactTrigger::Reactive);
    assert_eq!(ended[0].operation_id, started[0].operation_id);
    assert_eq!(deltas[0].operation_id, started[0].operation_id);
}

/// SDV for 压缩失败的事件：每次失败的压缩都以带错误的结束事件收尾，之后不再发布成功事件。
///
/// # Brief
/// 会话没有工具结果，脚本为「失败」：断言结束事件 2 条（裁剪后的压缩与整会话压缩）且都带
/// 错误，摘要增量为 0 条，回答与下游决定相同。
#[tokio::test]
async fn failed_reactive_compaction_publishes_ended_with_error() {
    let harness = plain_harness(4, &[FakeResult::Failed]).await;

    let answer = run_ask(&harness.root, downstream()).await;

    let ended = harness.ended.lock().unwrap();
    assert_eq!(ended.len(), 2);
    assert!(
        ended
            .iter()
            .all(|event| event.reason == CompactionEndReason::Auto && event.error.is_some())
    );
    assert!(harness.deltas.lock().unwrap().is_empty());
    assert_eq!(answer, downstream());
}

/// SDV for 压缩中止的事件：以 `Aborted` 结束且不带错误信息。
#[tokio::test]
async fn aborted_reactive_compaction_publishes_aborted_without_error() {
    let harness = plain_harness(2, &[FakeResult::Aborted]).await;

    run_ask(&harness.root, downstream()).await;

    let ended = harness.ended.lock().unwrap();
    assert_eq!(ended.len(), 1);
    assert_eq!(ended[0].reason, CompactionEndReason::Aborted);
    assert_eq!(ended[0].error, None);
}

/// SDV for 仅响应式模式：开关开启时手动压缩被接管，自定义指令原样传给摘要生成。
///
/// # Brief
/// 把 `CODEAGENT_FORCE_REACTIVE_ONLY` 设为 `1`，发布带自定义指令的手动压缩 hook，断言
/// 摘要生成 1 次、触发来源为响应式、自定义指令原样传入，决策为使用响应式压缩结果。
#[tokio::test]
async fn manual_request_is_taken_over_in_reactive_only_mode() {
    let _env = support::env_lock::env_lock();
    let harness = plain_harness(2, &[FakeResult::Success]).await;
    // SAFETY: 本用例持有环境变量锁，串行改动进程级开关。
    unsafe { std::env::set_var("CODEAGENT_FORCE_REACTIVE_ONLY", "1") };

    let decision = ask_manual(&harness.root, Some("聚焦接口")).await;
    // SAFETY: 同上；在断言前恢复，避免影响后续用例。
    unsafe { std::env::remove_var("CODEAGENT_FORCE_REACTIVE_ONLY") };

    assert_eq!(decision, "use_result");
    assert_eq!(
        harness.compact.requests(),
        vec![RequestRecord {
            committed: false,
            trigger: CompactTrigger::Reactive,
            model: "model-a".to_owned(),
            instructions: Some("聚焦接口".to_owned()),
            direction: None,
            message_id: None,
            trimmed_results: 0,
        }]
    );
}

/// SDV for 仅响应式模式：开关关闭时手动压缩走原有路径。
#[tokio::test]
async fn manual_request_continues_when_reactive_only_mode_is_off() {
    let _env = support::env_lock::env_lock();
    // SAFETY: 本用例持有环境变量锁，串行改动进程级开关。
    unsafe { std::env::remove_var("CODEAGENT_FORCE_REACTIVE_ONLY") };
    let harness = plain_harness(2, &[FakeResult::Success]).await;

    let decision = ask_manual(&harness.root, None).await;

    assert_eq!(decision, "continue");
    assert!(harness.compact.requests().is_empty());
}

/// SDV for 仅响应式模式：响应式路径生成失败时不回退，决策为「已接管但未成功」。
#[tokio::test]
async fn manual_request_fails_without_fallback_when_reactive_compaction_fails() {
    let _env = support::env_lock::env_lock();
    let harness = plain_harness(2, &[FakeResult::Failed]).await;
    // SAFETY: 本用例持有环境变量锁，串行改动进程级开关。
    unsafe { std::env::set_var("CODEAGENT_FORCE_REACTIVE_ONLY", "1") };

    let decision = ask_manual(&harness.root, None).await;
    // SAFETY: 同上；在断言前恢复，避免影响后续用例。
    unsafe { std::env::remove_var("CODEAGENT_FORCE_REACTIVE_ONLY") };

    assert_eq!(decision, "takeover_failed");
    let ended = harness.ended.lock().unwrap();
    assert_eq!(ended.len(), 1);
    assert!(ended[0].error.is_some());
}

/// SDV for 仅响应式模式：响应式路径生成被中止时不回退，决策为「已接管但未成功」。
#[tokio::test]
async fn manual_request_errors_without_fallback_when_reactive_compaction_aborts() {
    let _env = support::env_lock::env_lock();
    let harness = plain_harness(2, &[FakeResult::Aborted]).await;
    // SAFETY: 本用例持有环境变量锁，串行改动进程级开关。
    unsafe { std::env::set_var("CODEAGENT_FORCE_REACTIVE_ONLY", "1") };

    let decision = ask_manual(&harness.root, None).await;
    // SAFETY: 同上；在断言前恢复，避免影响后续用例。
    unsafe { std::env::remove_var("CODEAGENT_FORCE_REACTIVE_ONLY") };

    assert_eq!(decision, "takeover_failed");
    let ended = harness.ended.lock().unwrap();
    assert_eq!(ended.len(), 1);
    assert_eq!(ended[0].reason, CompactionEndReason::Aborted);
    assert_eq!(ended[0].error, None);
}

/// SDV for 仅响应式模式：接管成功时不发布 `delta` 与成功的 `ended`。
///
/// # Brief
/// 开关开启，发布手动压缩 hook，断言决策为使用响应式压缩结果，`started` 1 条，`delta` 与
/// `ended` 都是 0 条：成功事件由压缩主流程在提交成功之后发布。
#[tokio::test]
async fn manual_request_publishes_no_success_events_before_commit() {
    let _env = support::env_lock::env_lock();
    let harness = plain_harness(2, &[FakeResult::Success]).await;
    // SAFETY: 本用例持有环境变量锁，串行改动进程级开关。
    unsafe { std::env::set_var("CODEAGENT_FORCE_REACTIVE_ONLY", "1") };

    let decision = ask_manual(&harness.root, None).await;
    // SAFETY: 同上；在断言前恢复，避免影响后续用例。
    unsafe { std::env::remove_var("CODEAGENT_FORCE_REACTIVE_ONLY") };

    assert_eq!(decision, "use_result");
    assert_eq!(harness.started.lock().unwrap().len(), 1);
    assert_eq!(
        harness.started.lock().unwrap()[0].trigger,
        CompactTrigger::Reactive
    );
    assert_eq!(harness.deltas.lock().unwrap().len(), 0);
    assert_eq!(harness.ended.lock().unwrap().len(), 0);
}

/// SDV for 日志说明流程且不泄露正文：每一步都有一行日志，错误与摘要正文不进日志。
///
/// # Brief
/// 脚本为「失败、成功」：断言日志依次出现触发、裁剪、压缩、裁剪、压缩、重试六行，裁剪
/// 与压缩行带有第几步，触发行带有第几次超限；所有日志行都不含错误标记与摘要标记。
#[tokio::test]
async fn logs_tell_the_flow_and_never_leak_text() {
    let harness = mount_at(
        LOG_SESSION,
        huge_session(),
        &[FakeResult::Failed, FakeResult::Success],
        true,
    )
    .await;
    let captured: Arc<Mutex<Vec<String>>> = Arc::default();
    let subscriber = capturing_subscriber(Arc::clone(&captured));
    // 插件的日志经 Cordis 的执行器线程发出，线程局部的默认订阅器收不到；本目录只有本用例
    // 采集日志，因此装成进程级全局订阅器。全局订阅器只能设置一次，重复设置时沿用已有的。
    let _ = tracing::subscriber::set_global_default(subscriber);

    run_ask_at(&harness.root, LOG_SESSION, downstream()).await;

    // 多个用例共用进程级订阅器，只看本用例会话的日志行。
    let lines: Vec<String> = captured
        .lock()
        .unwrap()
        .iter()
        .filter(|line| line.contains(&format!("session_id={LOG_SESSION}")))
        .cloned()
        .collect();
    let flow: Vec<&str> = lines
        .iter()
        .filter_map(|line| {
            FLOW_MESSAGES
                .iter()
                .find(|name| line.contains(**name))
                .copied()
        })
        .collect();
    assert_eq!(
        flow,
        [
            "compact_reactive_triggered",
            "compact_reactive_trim_finished",
            "compact_reactive_compaction_finished",
            "compact_reactive_trim_finished",
            "compact_reactive_compaction_finished",
            "compact_reactive_retry",
        ],
        "the log must tell the flow: {lines:?}"
    );
    let compactions: Vec<&String> = lines
        .iter()
        .filter(|line| line.contains("compact_reactive_compaction_finished"))
        .collect();
    assert!(
        compactions[0].contains("messages_before=14")
            && compactions[0].contains("messages_after=14"),
        "a failed compaction leaves the session alone: {compactions:?}"
    );
    assert!(
        compactions[1].contains("messages_after=3"),
        "the shrunken session is the summary plus the last round: {compactions:?}"
    );
    let first_trim = lines
        .iter()
        .find(|line| line.contains("compact_reactive_trim_finished"))
        .expect("a trim line");
    assert!(first_trim.contains("trim_step=1"), "{first_trim}");
    assert!(
        lines
            .iter()
            .any(|line| line.contains("compact_reactive_trim_finished")
                && line.contains("trim_step=2")),
        "the second slice must be logged: {lines:?}"
    );
    assert!(
        lines
            .iter()
            .any(|line| line.contains("compact_reactive_triggered") && line.contains("attempt=1")),
        "the first over-limit must be logged: {lines:?}"
    );
    for line in &lines {
        assert!(!line.contains(ERROR_MARKER), "error text leaked: {line}");
        assert!(
            !line.contains(SUMMARY_MARKER),
            "summary text leaked: {line}"
        );
    }
}
