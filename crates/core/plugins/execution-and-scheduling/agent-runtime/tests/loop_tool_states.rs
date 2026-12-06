//! 工具调用终态事件的集成测试：每个工具调用得到结果后，客户端都会收到它的终态。
//!
//! 客户端在模型输出工具调用时只收到运行中的状态；没有终态时，它会把这次调用显示为
//! 已取消。这里确认批次执行的每条经过都会为每个调用发布终态。

#[path = "support/loop_services.rs"]
mod loop_services;
#[path = "support/tool_services.rs"]
mod tool_services;

use agent_runtime_contracts::execution_and_scheduling::*;
use agent_runtime_contracts::services::execution_and_scheduling::{LoopFactory, LoopHandle};
use agent_runtime_events::MessagePartUpdatedEvent;
use codeagent_plugin_agent_runtime::v2::loop_runtime::*;
use cordis_plugin_sdk::{InjectSpec, Listener, Runtime};
use core_contracts::CancellationToken;
use core_wire::events::message::{EventMessagePartUpdated, Part, ToolState};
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
    let mut chunks = vec![Chunk::BlockStart(BlockHeader {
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

/// 监听器记录的工具内容块状态，一行一个 `工具名:状态`，按发出的顺序排列。
type SeenToolStates = Arc<Mutex<Vec<String>>>;

/// 装配一个带工具权限的 Loop 引擎，并监听工具内容块的状态。
///
/// 返回宿主、Loop 引擎、工具运行时替身、运行上下文的 Fiber 句柄和监听器记录的状态。
/// 宿主和 Fiber 句柄必须由调用方持有到测试结束，否则运行上下文会提前关闭。
async fn engine_with_tool_states(
    fake: FakeToolRuntime,
    model: impl LlmRuntimeApi + 'static,
) -> (
    Runtime,
    LoopEngine,
    FakeToolRuntime,
    cordis_plugin_sdk::FiberHandle,
    SeenToolStates,
) {
    let host = Runtime::new(tokio::runtime::Handle::current());
    publish_model(&host, model).await;
    publish_sessions(&host).await;
    tool_services::publish_tools(&host, &fake).await;
    // Loop 通过运行上下文查找工具运行时服务，查找前必须在这里声明它。
    let (plugin_ctx, fiber) = loop_context(
        &host,
        InjectSpec::none()
            .require::<model_access_contracts::services::LlmRuntimeService>()
            .optional::<context_management_contracts::session::service::SessionService>()
            .optional::<tool_execution_contracts::ToolRuntimeService>(),
    )
    .await;
    let states = listen_tool_states(&plugin_ctx);
    let engine = LoopEngine::new()
        .with_plugin_ctx(plugin_ctx)
        .with_tool_authority(Arc::new(tool_execution_contracts::ToolAuthority::new()));
    (host, engine, fake, fiber, states)
}

/// 订阅内容块事件，把每个工具内容块的状态写成一行。
fn listen_tool_states(ctx: &cordis_plugin_sdk::PluginRunContext) -> SeenToolStates {
    let states = SeenToolStates::default();
    let sink = Arc::clone(&states);
    ctx.on::<MessagePartUpdatedEvent>(Listener::sync(move |_, event: EventMessagePartUpdated| {
        if let Part::ToolPart(part) = &event.properties.part {
            sink.lock()
                .unwrap()
                .push(format!("{}:{}", part.tool, status_name(&part.state)));
        }
        Ok(())
    }))
    .unwrap();
    states
}

/// 工具内容块当前状态的名字。
fn status_name(state: &ToolState) -> &'static str {
    match state {
        ToolState::Pending(_) => "pending",
        ToolState::Running(_) => "running",
        ToolState::Stalled(_) => "stalled",
        ToolState::Completed(_) => "completed",
        ToolState::Error(_) => "error",
    }
}

/// 返回目前已经记录的、处于 `status` 状态的工具内容块数量。
fn count_tool_states(states: &SeenToolStates, status: &str) -> usize {
    tool_states(states)
        .iter()
        .filter(|state| state.ends_with(&format!(":{status}")))
        .count()
}

/// 读取目前已经记录的工具内容块状态。
fn tool_states(states: &SeenToolStates) -> Vec<String> {
    states.lock().unwrap().clone()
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

/// SDV for `LoopEngine::publish_tool_state`
///
/// # Brief
/// 1. 模型在同一轮里返回三个可并行工具的调用，三个调用都不放行。
/// 2. 确认此时没有终态：每个调用只有运行中的状态。
/// 3. 放行后确认每个调用都发布了已完成终态，数量与调用数一致。
#[tokio::test]
async fn sdv_calls_that_finish_publish_a_completed_state() {
    let (_host, engine, fake, _fiber, states) = engine_with_tool_states(
        FakeToolRuntime::new(),
        calls_then_answer(vec![("a", "fast"), ("b", "fast"), ("c", "fast")]),
    )
    .await;
    let handle = Arc::new(engine.create(input()).unwrap());
    let running = Arc::clone(&handle);
    let task = tokio::spawn(async move { running.run().await });

    wait_for(|| fake.started_ids().len() == 3).await;
    assert_eq!(
        count_tool_states(&states, "completed"),
        0,
        "before the batch returns a call has no final state: {:?}",
        tool_states(&states)
    );

    fake.release("a");
    fake.release("b");
    fake.release("c");
    let report = task.await.unwrap();
    assert_eq!(report.outcome, LoopOutcome::Completed);
    assert_eq!(
        count_tool_states(&states, "completed"),
        3,
        "every call publishes a completed final state: {:?}",
        tool_states(&states)
    );
}

/// SDV for `LoopEngine::publish_tool_state`
///
/// # Brief
/// 1. 模型返回两个替身不提供的工具的调用，两个调用在准备时就被拒绝。
/// 2. 确认运行正常完成，每个调用都发布了出错终态。
#[tokio::test]
async fn sdv_calls_rejected_during_preparation_publish_an_error_state() {
    let (_host, engine, _fake, _fiber, states) = engine_with_tool_states(
        FakeToolRuntime::new(),
        calls_then_answer(vec![("a", "missing"), ("b", "missing")]),
    )
    .await;
    let report = engine.create(input()).unwrap().run().await;
    assert_eq!(report.outcome, LoopOutcome::Completed);
    assert_eq!(
        count_tool_states(&states, "error"),
        2,
        "a call rejected before it runs publishes an error final state: {:?}",
        tool_states(&states)
    );
}

/// SDV for `LoopEngine::publish_tool_state`
///
/// # Brief
/// 1. 模型返回三个必须独占执行的调用；第一个调用执行期间中断运行，再放行它。
/// 2. 确认运行结果为已中断，三个调用都发布了终态，包括没有执行的两个。
#[tokio::test]
async fn sdv_calls_cancelled_before_they_run_publish_an_error_state() {
    let (_host, engine, fake, _fiber, states) = engine_with_tool_states(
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
    assert_eq!(
        count_tool_states(&states, "error"),
        3,
        "every call publishes a final state, including the two that never ran: {:?}",
        tool_states(&states)
    );
}
