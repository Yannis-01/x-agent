//! 工具调用开始和结束事件的集成测试：每个工具调用即将执行时发布开始事件，得到结果时发布
//! 结束事件。
//!
//! 客户端在模型输出工具调用时只收到这次调用的内容块；没有结束事件时，它会把这次调用显示为
//! 已取消。这里确认批次执行的每条经过都会为每个调用发布结束事件，没有开始执行的调用只有
//! 结束事件。

#[path = "support/loop_services.rs"]
mod loop_services;
#[path = "support/tool_services.rs"]
mod tool_services;

use agent_runtime_contracts::execution_and_scheduling::*;
use agent_runtime_contracts::services::execution_and_scheduling::events::{
    ToolCallCompletedEvent, ToolCallStartedEvent,
};
use agent_runtime_contracts::services::execution_and_scheduling::{LoopFactory, LoopHandle};
use codeagent_plugin_agent_runtime::v2::loop_runtime::*;
use cordis_plugin_sdk::{InjectSpec, Listener, Runtime};
use core_contracts::CancellationToken;
use futures_util::StreamExt;
use loop_services::{TestModel, loop_context, prepared, publish_model, publish_sessions, reply};
use model_access_contracts::inference::{BlockHeader, Chunk, ContentBlock, LlmRuntimeApi};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};
use tool_services::FakeToolRuntime;

/// 等待工具运行时的最长时间；超过它说明被测行为没有发生，测试失败而不是挂住。
const WAIT: std::time::Duration = std::time::Duration::from_secs(5);

/// 直接运行 Loop 引擎时使用的一次运行输入。
///
/// 调用工具需要有效的调用方身份，所以这里必须带上 Agent 标识。
fn input() -> LoopInput {
    LoopInput {
        is_mute: None,
        runtime_id: "rt".into(),
        session_id: "s".into(),
        agent_instance_id: "a".into(),
        submission_id: "sub".into(),
        run_id: "r".into(),
        agent_context: Arc::new(AgentContext {
            agent_id: AgentId::from("agent"),
            ..Default::default()
        }),
        prompt: Prompt::text("run the tools"),
        cancellation: CancellationToken::new(),
        origin: InputOrigin::User,
        limits: LoopLimits::default(),
    }
}

/// 一个工具调用块；调用参数里带着调用标识，替身按它区分不同的调用。
fn call_block(id: &str, name: &str) -> ContentBlock {
    ContentBlock::ToolUse {
        id: id.into(),
        name: name.into(),
        input: serde_json::json!({ "value": id }),
        caller: None,
        cache_control: None,
    }
}

/// 模型流：先发出带消息标识的开始标记，再完成每个工具调用块，最后以包含这些调用的
/// 回复结束。开始标记让内容块事件能标明所属的消息。
fn call_chunks(calls: &[(&str, &str)]) -> Vec<Chunk> {
    let blocks = calls
        .iter()
        .map(|(id, name)| call_block(id, name))
        .collect::<Vec<_>>();
    let mut chunks = vec![Chunk::Start(BlockHeader {
        attempt_id: 1,
        message_id: Some("3f9c1a7b-2d4e-4c8e-9a1b-0c5d6e7f8a9b".into()),
        model_request_id: None,
        generation: None,
        resolved_model_id: "model".into(),
        resolved_model_name: None,
        logical_model_id: None,
        logical_model_name: None,
    })];
    for (index, block) in blocks.iter().enumerate() {
        chunks.push(Chunk::BlockCompleted {
            block_index: index as u32,
            block: block.clone(),
        });
    }
    chunks.push(reply(blocks, 1));
    chunks
}

/// 模型流：一个正文块，再以纯文本的成功终态结束。
fn answer_chunks() -> Vec<Chunk> {
    let text = ContentBlock::Text {
        text: "done".into(),
        citations: None,
        cache_control: None,
    };
    vec![
        Chunk::BlockCompleted {
            block_index: 0,
            block: text.clone(),
        },
        reply(vec![text], 1),
    ]
}

/// 第 1 次请求返回给定的工具调用，之后每次请求都只回复一句正文的模型。
fn calls_then_answer(calls: Vec<(&'static str, &'static str)>) -> impl LlmRuntimeApi + 'static {
    let first = Arc::new(AtomicBool::new(true));
    let calls = Arc::new(calls);
    TestModel(move |_| {
        let first = Arc::clone(&first);
        let calls = Arc::clone(&calls);
        Ok(prepared(move |_| {
            let chunks = if first.swap(false, Ordering::SeqCst) {
                call_chunks(&calls)
            } else {
                answer_chunks()
            };
            futures_util::stream::iter(chunks).boxed()
        }))
    })
}

/// 按发布顺序记录工具调用的开始和结束。
#[derive(Default, Clone)]
struct SeenToolCalls {
    started: Vec<String>,
    completed: Vec<(String, &'static str)>,
}

/// 一个工具结果的名字。
fn result_name(result: &ToolResult) -> &'static str {
    match result {
        ToolResult::Completed(_) => "Completed",
        ToolResult::Failed { .. } => "Failed",
        ToolResult::Rejected { .. } => "Rejected",
        ToolResult::Cancelled => "Cancelled",
        ToolResult::Skipped => "Skipped",
        ToolResult::OutcomeUnknown => "OutcomeUnknown",
    }
}

/// 订阅工具调用的开始和结束事件，记下每个事件的调用标识和结果。
fn listen_tool_states(ctx: &cordis_plugin_sdk::PluginRunContext) -> Arc<Mutex<SeenToolCalls>> {
    let seen = Arc::new(Mutex::new(SeenToolCalls::default()));
    {
        let sink = Arc::clone(&seen);
        ctx.on(Listener::<ToolCallStartedEvent>::sync(move |_, payload| {
            sink.lock()
                .unwrap()
                .started
                .push(payload.properties.call_id);
            Ok(())
        }))
        .unwrap();
    }
    {
        let sink = Arc::clone(&seen);
        ctx.on(Listener::<ToolCallCompletedEvent>::sync(
            move |_, payload| {
                sink.lock().unwrap().completed.push((
                    payload.properties.call_id,
                    result_name(&payload.properties.result),
                ));
                Ok(())
            },
        ))
        .unwrap();
    }
    seen
}

/// 读取目前已经记录的工具调用事件。
fn tool_calls_seen(seen: &SeenToolCalls) -> SeenToolCalls {
    seen.clone()
}

/// 等到条件成立；超过 [`WAIT`] 让测试失败，避免测试挂住。
async fn wait_for(condition: impl Fn() -> bool) {
    let waited = tokio::time::timeout(WAIT, async {
        while !condition() {
            tokio::task::yield_now().await;
        }
    })
    .await;
    assert!(waited.is_ok(), "timed out waiting for the tool runtime");
}

/// 装配一个带工具权限的 Loop 引擎，并监听工具内容块的状态。
///
/// 返回宿主、Loop 引擎、工具运行时替身、运行上下文的 Fiber 句柄和监听器记录的事件。
/// 宿主和 Fiber 句柄必须由调用方持有到测试结束，否则运行上下文会提前关闭。
async fn engine_with_tool_states(
    fake: FakeToolRuntime,
    model: impl LlmRuntimeApi + 'static,
) -> (
    Runtime,
    LoopEngine,
    FakeToolRuntime,
    cordis_plugin_sdk::FiberHandle,
    Arc<Mutex<SeenToolCalls>>,
) {
    let host = Runtime::new(tokio::runtime::Handle::current());
    publish_model(&host, model).await;
    let sessions = publish_sessions(&host).await;
    loop_services::publish_session_context(&host, &sessions).await;
    tool_services::publish_tools(&host, &fake).await;
    // Loop 通过运行上下文查找工具运行时服务，查找前必须在这里声明它。
    let (plugin_ctx, fiber) = loop_context(
        &host,
        InjectSpec::none()
            .require::<model_access_contracts::services::LlmRuntimeService>()
            .require::<loop_services::ContextService>()
            .require::<context_management_contracts::session::service::SessionService>()
            .optional::<tool_execution_contracts::ToolRuntimeService>(),
    )
    .await;
    let states = listen_tool_states(&plugin_ctx);
    let engine = LoopEngine::new()
        .with_plugin_ctx(plugin_ctx)
        .with_tool_authority(Arc::new(tool_execution_contracts::ToolAuthority::new()));
    (host, engine, fake, fiber, states)
}

/// 用给定的两个调用跑完一次运行：等到两个调用都开始执行后放行它们。
///
/// 返回监听器记录的工具调用事件和运行报告。
async fn engine_with_two_calls(
    calls: &[(&'static str, &'static str)],
) -> (SeenToolCalls, LoopReport) {
    let (_host, engine, fake, _fiber, seen) =
        engine_with_tool_states(FakeToolRuntime::new(), calls_then_answer(calls.to_vec())).await;
    let handle = Arc::new(engine.create(input()).unwrap());
    let running = Arc::clone(&handle);
    let task = tokio::spawn(async move { running.run().await });

    let expected = calls.len();
    wait_for(|| fake.started_ids().len() == expected).await;
    for (id, _) in calls {
        fake.release(id);
    }
    // 运行结束后再读取记录：读取期间不能持有锁，否则运行里的监听器写不进来。
    let report = task.await.unwrap();
    (tool_calls_seen(&seen.lock().unwrap()), report)
}

/// SDV for `LoopEngine::notify_tool_started`
///
/// # Brief
/// 1. 模型在同一轮里返回两个可并行工具的调用。
/// 2. 确认每个调用各有一条开始事件和一条结束事件，都带模型给出的调用标识。
#[tokio::test]
async fn sdv_each_call_has_its_own_start_and_completion() {
    let (seen, report) = engine_with_two_calls(&[("call-a", "fast"), ("call-b", "fast")]).await;

    assert_eq!(report.outcome, LoopOutcome::Completed);
    assert_eq!(seen.started, ["call-a", "call-b"]);
    assert_eq!(
        seen.completed,
        [
            ("call-a".to_owned(), "Completed"),
            ("call-b".to_owned(), "Completed")
        ]
    );
}

/// SDV for `LoopEngine::notify_tool_completed`
///
/// # Brief
/// 1. 模型在同一轮里返回三个可并行工具的调用，三个调用都不放行。
/// 2. 确认此时三个调用都有开始事件、没有结束事件。
/// 3. 放行后确认每个调用都发布了已完成结束事件，数量与调用数一致。
#[tokio::test]
async fn sdv_calls_that_finish_publish_start_and_completed() {
    let (_host, engine, fake, _fiber, seen) = engine_with_tool_states(
        FakeToolRuntime::new(),
        calls_then_answer(vec![("a", "fast"), ("b", "fast"), ("c", "fast")]),
    )
    .await;
    let handle = Arc::new(engine.create(input()).unwrap());
    let running = Arc::clone(&handle);
    let task = tokio::spawn(async move { running.run().await });

    wait_for(|| fake.started_ids().len() == 3).await;
    let before = tool_calls_seen(&seen.lock().unwrap());
    assert_eq!(before.started, ["a", "b", "c"]);
    assert!(
        before.completed.is_empty(),
        "a call that has not returned has no completion event: {:?}",
        before.completed
    );

    fake.release("a");
    fake.release("b");
    fake.release("c");
    let report = task.await.unwrap();
    assert_eq!(report.outcome, LoopOutcome::Completed);
    let after = tool_calls_seen(&seen.lock().unwrap());
    assert_eq!(
        after.completed,
        [
            ("a".to_owned(), "Completed"),
            ("b".to_owned(), "Completed"),
            ("c".to_owned(), "Completed")
        ],
        "every call publishes a completed event when it returns"
    );
}

/// SDV for `LoopEngine::notify_tool_completed`
///
/// # Brief
/// 1. 模型返回两个替身不提供的工具的调用，两个调用在准备时就被拒绝。
/// 2. 确认运行正常完成：没有调用发布开始事件，每个调用都发布了结果为被拒绝的结束事件。
#[tokio::test]
async fn sdv_calls_rejected_during_preparation_publish_completed_only() {
    let (_host, engine, _fake, _fiber, seen) = engine_with_tool_states(
        FakeToolRuntime::new(),
        calls_then_answer(vec![("a", "missing"), ("b", "missing")]),
    )
    .await;
    let report = engine.create(input()).unwrap().run().await;
    assert_eq!(report.outcome, LoopOutcome::Completed);
    let seen = tool_calls_seen(&seen.lock().unwrap());
    assert!(
        seen.started.is_empty(),
        "a call rejected before it runs has no start event: {:?}",
        seen.started
    );
    assert_eq!(
        seen.completed,
        [("a".to_owned(), "Rejected"), ("b".to_owned(), "Rejected")]
    );
}

/// SDV for `LoopEngine::notify_tool_completed`
///
/// # Brief
/// 1. 模型返回三个必须独占执行的调用；第一个调用执行期间中断运行，再放行它。
/// 2. 确认运行结果为已中断，只有第一个调用发布了开始事件，三个调用都发布了结束事件，
///    包括没有执行的两个。
#[tokio::test]
async fn sdv_calls_cancelled_before_they_run_publish_completed_only() {
    let (_host, engine, fake, _fiber, seen) = engine_with_tool_states(
        FakeToolRuntime::new(),
        calls_then_answer(vec![("a", "solo"), ("b", "solo"), ("c", "solo")]),
    )
    .await;
    let handle = Arc::new(engine.create(input()).unwrap());
    let running = Arc::clone(&handle);
    let task = tokio::spawn(async move { running.run().await });

    wait_for(|| fake.started_ids().len() == 1).await;
    handle.abort();
    fake.release("a");
    let report = task.await.unwrap();
    assert_eq!(report.outcome, LoopOutcome::Interrupted);
    assert_eq!(
        fake.started_ids(),
        ["a"],
        "no call after the interrupted one starts running"
    );
    let seen = tool_calls_seen(&seen.lock().unwrap());
    assert_eq!(seen.started, ["a"]);
    assert_eq!(
        seen.completed,
        [
            ("a".to_owned(), "Cancelled"),
            ("b".to_owned(), "Cancelled"),
            ("c".to_owned(), "Cancelled")
        ],
        "every call publishes a completion event, including the two that never ran"
    );
}
