//! 验证 Loop 在轮间写入监听器请求的系统通知，并向生命周期监听器报告每轮用量。
//!
//! 监听器在一次 Turn 结束后把通知正文放进 `LoopPayload.extras["loop.notice"]`；
//! Loop 在下一个 Turn 开始前把它写成一条合成的用户消息。设置通知的 Turn 是最后一个 Turn 时
//! 没有下一个 Turn，通知不写入。写入失败只记一条错误，运行照常进行。

#[path = "support/loop_services.rs"]
mod loop_services;

use agent_runtime_contracts::execution_and_scheduling::*;
use agent_runtime_contracts::services::execution_and_scheduling::events::LoopLifecycleWaterfall;
use agent_runtime_contracts::services::execution_and_scheduling::{
    LoopFactory, LoopHandle, LoopLifecycleHook, LoopLifecycleStage,
};
use codeagent_plugin_agent_runtime::v2::loop_runtime::*;
use context_management_contracts::context::service::ContextService;
use context_management_contracts::session::service::SessionService;
use context_management_contracts::session::{Message, MessageBlock, MessageExt};
use cordis_plugin_sdk::{FiberHandle, InjectSpec, Listener, PluginRunContext, Runtime};
use futures_util::StreamExt;
use loop_services::{
    RecordingSessions, TestContext, TestModel, final_answer_model, loop_context, prepared,
    publish_context, publish_model, publish_sessions, tool_then_final_model,
};
use model_access_contracts::inference::{AdapterMessage, LlmRuntimeApi, MessageContent};
use serde_json::Value;
use std::sync::{Arc, Mutex};

/// 一轮结束后请求写入会话的通知正文。
const NOTICE: &str = "budget reached";

/// 记录每次模型请求的消息，并在第一次请求后请求一个工具调用的模型；
/// 之后记录每一轮请求收到的消息，供核对通知是否到达模型。
fn recording_two_turn_model() -> (
    impl LlmRuntimeApi + 'static,
    Arc<Mutex<Vec<Vec<AdapterMessage>>>>,
) {
    let requests = Arc::new(Mutex::new(Vec::<Vec<AdapterMessage>>::new()));
    let seen = Arc::clone(&requests);
    let first = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let model = TestModel(move |_| {
        let seen = Arc::clone(&seen);
        let first = Arc::clone(&first);
        Ok(prepared(move |call| {
            let chunks = if first.swap(false, std::sync::atomic::Ordering::SeqCst) {
                loop_services::tool_call_answer()
            } else {
                // 最终答复先发内容块完成分片：Loop 只在块完成时把助手消息写入会话。
                vec![
                    model_access_contracts::inference::Chunk::BlockCompleted {
                        block_index: 0,
                        block: model_access_contracts::inference::ContentBlock::Text {
                            text: "done".into(),
                            citations: None,
                            cache_control: None,
                        },
                    },
                    loop_services::final_answer(),
                ]
            };
            seen.lock().unwrap().push(call.messages.clone());
            futures_util::stream::iter(chunks).boxed()
        }))
    });
    (model, requests)
}

fn input() -> LoopInput {
    LoopInput {
        runtime_id: "rt".into(),
        session_id: "s".into(),
        agent_instance_id: "a".into(),
        submission_id: "sub".into(),
        run_id: "r".into(),
        agent_context: Default::default(),
        prompt: Prompt::text("hello"),
        cancellation: Default::default(),
        is_mute: None,
        origin: InputOrigin::User,
        limits: LoopLimits::default(),
    }
}

/// 一次直接运行 Loop 的宿主资源。
struct Harness {
    /// 宿主和 Fiber 句柄必须活到运行结束，否则运行上下文会提前关闭。
    _host: Runtime,
    _fiber: FiberHandle,
    engine: LoopEngine,
    sessions: RecordingSessions,
    /// 每次生命周期 waterfall 的监听器看到的 `extras` 里是否带着通知键，按发生顺序。
    carried: Arc<Mutex<Vec<bool>>>,
}

/// 装配宿主并返回 Loop 引擎：发布给定的模型，登记一个在每轮结束后请求写入通知的生命周期
/// 监听器，发布会话服务替身。
async fn harness(
    model: impl model_access_contracts::inference::LlmRuntimeApi + 'static,
) -> Harness {
    let host = Runtime::new(tokio::runtime::Handle::current());
    let sessions = publish_sessions(&host).await;
    let context = TestContext::default();
    context.attach_sessions(&sessions);
    publish_context(&host, context).await;
    publish_model(&host, model).await;
    let (plugin_ctx, fiber) = loop_context(
        &host,
        InjectSpec::none()
            .require::<ContextService>()
            .require::<model_access_contracts::services::LlmRuntimeService>()
            .optional::<SessionService>(),
    )
    .await;
    with_notice_listener(host, plugin_ctx, fiber, sessions).await
}

/// 装配一个不声明会话服务的宿主：Loop 取不到会话写入服务。
async fn harness_without_sessions(
    model: impl model_access_contracts::inference::LlmRuntimeApi + 'static,
) -> Harness {
    let host = Runtime::new(tokio::runtime::Handle::current());
    let context = TestContext::default();
    publish_context(&host, context).await;
    publish_model(&host, model).await;
    let (plugin_ctx, fiber) = loop_context(
        &host,
        InjectSpec::none()
            .require::<ContextService>()
            .require::<model_access_contracts::services::LlmRuntimeService>(),
    )
    .await;
    with_notice_listener(host, plugin_ctx, fiber, RecordingSessions::default()).await
}

/// 登记一个在每轮结束后请求写入通知的生命周期监听器，并返回带着它的 Loop 引擎。
///
/// 监听器同时记下每次 waterfall 看到的 `extras` 里是否带着通知键。
async fn with_notice_listener(
    host: Runtime,
    plugin_ctx: PluginRunContext,
    fiber: FiberHandle,
    sessions: RecordingSessions,
) -> Harness {
    let carried = Arc::new(Mutex::new(Vec::<bool>::new()));
    let seen = Arc::clone(&carried);
    plugin_ctx
        .on::<LoopLifecycleWaterfall>(Listener::around(
            move |_, mut hook: LoopLifecycleHook, next| {
                let seen = Arc::clone(&seen);
                Box::pin(async move {
                    if hook.stage == LoopLifecycleStage::AfterTurnEnd {
                        hook.payload
                            .extras
                            .insert(LOOP_NOTICE_EXTRAS_KEY.to_owned(), NOTICE.to_owned());
                    }
                    seen.lock()
                        .unwrap()
                        .push(hook.payload.extras.contains_key(LOOP_NOTICE_EXTRAS_KEY));
                    next.run(hook).await
                })
            },
        ))
        .unwrap();
    Harness {
        _host: host,
        _fiber: fiber,
        engine: LoopEngine::new().with_plugin_ctx(plugin_ctx),
        sessions,
        carried,
    }
}

/// 运行一次 Loop 并返回报告。
async fn run(engine: &LoopEngine) -> LoopReport {
    engine.create(input()).unwrap().run().await
}

/// 会话里带轮间通知标记的消息在已写入消息中的下标。
fn notice_indexes(sessions: &RecordingSessions) -> Vec<usize> {
    sessions
        .appended()
        .iter()
        .enumerate()
        .filter(|(_, message)| {
            message
                .conversation()
                .is_some_and(|body| body.head.meta.contains_key(LOOP_NOTICE_META_KEY))
        })
        .map(|(index, _)| index)
        .collect()
}

/// 轮间通知在下一个 Turn 开始前写入会话：一条合成的用户消息，位于本轮工具结果之后、
/// 下一轮模型请求之前。
#[tokio::test]
async fn a_notice_set_after_a_turn_is_written_before_the_next_turn() {
    let h = harness(recording_two_turn_model().0).await;

    let report = run(&h.engine).await;

    assert_eq!(report.outcome, LoopOutcome::Completed);
    assert_eq!(report.turns.len(), 2);
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    let appended = h.sessions.appended();
    let indexes = notice_indexes(&h.sessions);
    assert_eq!(indexes.len(), 1, "通知恰好写入一次");
    let notice = &appended[indexes[0]];
    let body = notice.conversation().expect("a notice is a user message");
    assert!(matches!(notice, Message::User(_)));
    assert!(body.synthesized);
    assert_eq!(
        body.head
            .meta
            .get(LOOP_NOTICE_META_KEY)
            .and_then(Value::as_str),
        Some("true")
    );
    assert_eq!(
        body.head.meta.len(),
        1,
        "通知只带轮间通知标记，不带输入来源标记：{:?}",
        body.head.meta
    );
    assert!(
        matches!(
            body.content.as_slice(),
            [MessageBlock::Text { text }] if text == NOTICE
        ),
        "通知的正文就是监听器给出的正文：{:?}",
        body.content
    );
    // 通知在下一轮开始前写入：它位于本轮的工具结果之后。
    let tool_results = appended
        .iter()
        .enumerate()
        .filter(|(_, message)| matches!(message, Message::Tool(_)))
        .map(|(index, _)| index)
        .collect::<Vec<_>>();
    assert_eq!(tool_results.len(), 1, "第一轮的工具结果写入会话");
    assert!(
        indexes[0] > tool_results[0],
        "通知的下标 {} 必须大于工具结果的下标 {}",
        indexes[0],
        tool_results[0]
    );
    // 第二轮以最终答复结束：它的助手消息在通知之后写入。测试替身的最终答复要先发内容块完成分片，
    // Loop 才会把它写入会话。
    let assistant = appended
        .iter()
        .enumerate()
        .filter(|(_, message)| matches!(message, Message::Assistant(_)))
        .map(|(index, _)| index)
        .collect::<Vec<_>>();
    assert_eq!(assistant.len(), 2, "两轮各写入一条助手消息");
    assert!(
        indexes[0] < assistant[1],
        "通知的下标 {} 必须小于第二轮助手消息的下标 {}",
        indexes[0],
        assistant[1]
    );
    assert!(
        appended[..indexes[0]]
            .iter()
            .all(|message| message.conversation().is_none_or(|body| !body.synthesized)),
        "通知之前只有本次运行的输入、模型回复和工具结果"
    );
}

/// Loop 取走上一次的通知：监听器在第一轮结束时放入的通知键，之后每次生命周期 waterfall
/// 都不再看到它。监听器在每次 waterfall 里先看 `extras` 再放自己的通知，所以只有第一轮结束后的
/// 那一次看到通知键。
#[tokio::test]
async fn a_notice_is_taken_from_the_payload_after_the_turn_ends() {
    let h = harness(recording_two_turn_model().0).await;

    let report = run(&h.engine).await;

    assert_eq!(report.outcome, LoopOutcome::Completed);
    assert_eq!(report.turns.len(), 2);
    assert_eq!(
        h.carried.lock().unwrap().as_slice(),
        [false, false, true, false, true, false],
        "通知键只在每一轮结束后的那一次 waterfall 里出现"
    );
}

/// 设置通知的那一轮是最后一轮：没有下一轮，通知不写入会话。
#[tokio::test]
async fn a_notice_set_on_the_last_turn_is_not_written() {
    let h = harness(final_answer_model()).await;

    let report = run(&h.engine).await;

    assert_eq!(report.outcome, LoopOutcome::Completed);
    assert_eq!(report.turns.len(), 1, "模型直接给出最终答复，只有一轮");
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    assert!(
        notice_indexes(&h.sessions).is_empty(),
        "最后一轮设置的通知没有下一轮可以写入：{:?}",
        h.sessions.appended()
    );
    // 会话里只有本次运行的输入与回复；漏到最后一条的内容块写入，所以写进去的就是这两条。
    assert_eq!(
        h.sessions.appended().len(),
        2,
        "会话里只有本次运行的输入与回复"
    );
}

/// 通知写入失败：记一条轮次结算阶段的错误，通知丢弃，运行照常完成，模型的两轮请求都发出。
#[tokio::test]
async fn a_notice_that_cannot_be_written_is_dropped_without_failing_the_run() {
    // 通知是本次运行写入的第 4 条消息：输入、工具调用、工具结果之后。第二轮的最终答复不带内容块
    // 完成分片，不写入会话，所以被拒绝的只有通知这一条。
    let h = harness(tool_then_final_model()).await;
    // 本次运行依次写入输入、工具调用与工具结果；第 4 条是轮间通知，只让这一条写入失败，
    // 之后的最终回复照常写入。
    h.sessions.refuse_append_at(4);

    let report = run(&h.engine).await;

    assert_eq!(report.outcome, LoopOutcome::Completed, "通知丢失不影响运行");
    assert_eq!(report.turns.len(), 2);
    assert_eq!(report.errors.len(), 1, "{:?}", report.errors);
    let error = &report.errors[0];
    assert_eq!(
        (error.phase, error.reason),
        (ErrorPhase::TurnEnd, LoopErrorReason::AfterHook)
    );
    assert!(
        error.turn_id.is_none(),
        "错误不归到任何一轮上，否则那一轮会被当成出错：{error:?}"
    );
    assert!(
        report
            .turns
            .iter()
            .all(|turn| turn.errors.is_empty() && turn.succeeded),
        "两轮都没有出错：{:?}",
        report.turns
    );
    assert!(
        notice_indexes(&h.sessions).is_empty(),
        "没有写入的通知不留在会话里"
    );
    assert_eq!(
        h.sessions.appended().len(),
        4,
        "写入输入、工具调用、工具结果与最终回复，通知被丢弃"
    );
}

/// 没有会话服务：会话服务是必需依赖，运行在写入用户输入处失败。#[tokio::test]
async fn without_a_session_service_the_run_fails_before_any_turn() {
    let h = harness_without_sessions(tool_then_final_model()).await;

    let report = run(&h.engine).await;

    // 会话服务是 Loop 的必需依赖：没有它时运行在写入用户输入处失败，不会开启轮次。
    assert_eq!(report.outcome, LoopOutcome::Failed);
    assert_eq!(report.errors.len(), 1, "{:?}", report.errors);
    assert_eq!(report.errors[0].phase, ErrorPhase::LoopStart);
    assert_eq!(report.errors[0].reason, LoopErrorReason::HandlerFailed);
    assert_eq!(report.turns.len(), 0);
}

/// 通知到达模型：下一轮的请求由会话消息装配，通知排在工具结果之后。
#[tokio::test]
async fn the_notice_reaches_the_model_in_the_next_turn() {
    let (model, requests) = recording_two_turn_model();
    let h = harness(model).await;

    let report = run(&h.engine).await;

    assert_eq!(report.outcome, LoopOutcome::Completed);
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    let requests = requests.lock().unwrap();
    assert_eq!(requests.len(), 2, "两轮模型请求都发出");
    // 上一轮的工具结果和通知都是用户侧消息，按写入顺序排列：通知在后。
    let positions = |predicate: fn(&AdapterMessage) -> bool| -> Vec<usize> {
        requests[1]
            .iter()
            .enumerate()
            .filter(|(_, message)| predicate(message))
            .map(|(index, _)| index)
            .collect()
    };
    let is_notice =
        |message: &AdapterMessage| message.content == MessageContent::Text(NOTICE.into());
    let is_tool_result = |message: &AdapterMessage| {
        matches!(&message.content, MessageContent::Blocks(blocks) if blocks
            .iter()
            .any(|block| matches!(block, model_access_contracts::inference::ContentBlock::ToolResult { .. })))
    };
    let notice = positions(is_notice);
    let tool_results = positions(is_tool_result);
    assert_eq!(
        notice,
        [requests[1].len() - 1],
        "通知是第二轮请求的最后一条消息"
    );
    assert_eq!(tool_results.len(), 1, "第二轮请求带着上一轮的工具结果");
    assert!(tool_results[0] < notice[0], "通知排在工具结果之后");
}
