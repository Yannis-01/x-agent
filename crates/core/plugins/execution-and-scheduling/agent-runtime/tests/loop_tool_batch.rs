//! 工具批次调度的集成测试：执行方式判定、结果归集顺序、取消结算和计数。

#[path = "support/loop_services.rs"]
mod loop_services;
#[path = "support/tool_services.rs"]
mod tool_services;

use agent_runtime_contracts::execution_and_scheduling::*;
use agent_runtime_contracts::services::execution_and_scheduling::{
    AgentRuntimeService, LoopFactory, LoopHandle,
};
use codeagent_plugin_agent_runtime::AgentRuntimePlugin;
use codeagent_plugin_agent_runtime::v2::loop_runtime::LoopEngine;
use cordis_plugin_sdk::{InjectSpec, Runtime, ServiceLease};
use core_contracts::CancellationToken;
use futures_util::StreamExt;
use loop_services::{
    TestContext, TestModel, prepared, publish_context, publish_model, publish_sessions, reply,
};
use model_access_contracts::inference::{Chunk, ContentBlock, LlmRuntimeApi, MessageContent};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};
use tool_services::FakeToolRuntime;

/// 等待工具运行时的最长时间；超过它说明被测行为没有发生，测试失败而不是挂住。
const WAIT: std::time::Duration = std::time::Duration::from_secs(5);

/// 一个已取消的工具调用写入会话的文字；`ToolResult::Cancelled` 不带说明，使用固定文字。
const CANCELLED: &str = "tool call cancelled";

/// 直接运行 Loop 引擎时使用的一次运行输入。
///
/// 调用工具需要有效的调用方身份，所以这里必须带上 Agent 标识；经 Runtime 运行时，
/// Runtime 会从 `AgentOptions` 里填好它。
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

/// 记录模型每次请求里收到的工具结果文字，按请求先后和块在请求里的先后排列。
///
/// 工具结果会交给下一次模型请求，这里的顺序就是 Loop 归集结果的顺序。
#[derive(Clone, Default)]
struct SeenResults(Arc<Mutex<Vec<Vec<String>>>>);

impl SeenResults {
    /// 按请求先后返回每次请求里的工具结果文字。
    fn requests(&self) -> Vec<Vec<String>> {
        self.0.lock().unwrap().clone()
    }

    /// 记录一次请求里的工具结果文字。
    fn record(&self, call: &model_access_contracts::inference::AdapterCall) {
        let texts = call
            .messages
            .iter()
            .filter_map(|message| match &message.content {
                MessageContent::Blocks(blocks) => Some(blocks.as_slice()),
                MessageContent::Text(_) => None,
            })
            .flatten()
            .filter_map(|block| match block {
                ContentBlock::ToolResult {
                    content: Some(MessageContent::Text(text)),
                    ..
                } => Some(text.clone()),
                _ => None,
            })
            .collect();
        self.0.lock().unwrap().push(texts);
    }
}

/// 第 1 次请求返回给定的工具调用，之后给出最终答复的模型；同时把每次请求里收到的
/// 工具结果记到 `seen`。
fn tool_then_answer(calls: Vec<(&str, &str)>, seen: SeenResults) -> impl LlmRuntimeApi + 'static {
    let blocks = calls
        .iter()
        .map(|(id, name)| call_block(id, name))
        .collect();
    blocks_then_answer(blocks, seen)
}

/// 第 1 次请求返回给定的调用块，之后给出最终答复的模型；同时把每次请求里收到的
/// 工具结果记到 `seen`。
fn blocks_then_answer(
    blocks: Vec<ContentBlock>,
    seen: SeenResults,
) -> impl LlmRuntimeApi + 'static {
    let first = Arc::new(AtomicBool::new(true));
    let blocks = Arc::new(blocks);
    TestModel(move |_| {
        let first = Arc::clone(&first);
        let blocks = Arc::clone(&blocks);
        let seen = seen.clone();
        Ok(prepared(move |call| {
            seen.record(&call);
            let chunks = if first.swap(false, Ordering::SeqCst) {
                call_chunks(&blocks)
            } else {
                answer_chunks()
            };
            futures_util::stream::iter(chunks).boxed()
        }))
    })
}

/// 一个工具调用块；调用参数里带着调用标识，替身按它区分不同的调用。
fn call_block(id: &str, name: &str) -> ContentBlock {
    ContentBlock::ToolUse {
        id: id.into(),
        name: (*name).into(),
        input: serde_json::json!({ "value": id }),
        caller: None,
        cache_control: None,
    }
}

/// 模型流：先完成每个工具调用块，再以包含这些工具调用的回复结束。
fn call_chunks(calls: &[ContentBlock]) -> Vec<Chunk> {
    let mut chunks: Vec<Chunk> = calls
        .iter()
        .enumerate()
        .map(|(index, block)| Chunk::BlockCompleted {
            block_index: index as u32,
            block: block.clone(),
        })
        .collect();
    chunks.push(reply(calls.to_vec(), 1));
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

/// 发布模型服务、会话服务替身和工具运行时替身，激活带工具权限的 Runtime。
///
/// 返回宿主、运行时服务、工具运行时替身和会话替身。宿主必须由调用方持有到测试结束，
/// 否则服务会提前关闭。
async fn runtime_with_tools(
    model: impl LlmRuntimeApi + 'static,
) -> (
    Runtime,
    ServiceLease<AgentRuntimeService>,
    FakeToolRuntime,
    loop_services::RecordingSessions,
) {
    runtime_with(FakeToolRuntime::new(), model).await
}

/// 用一个已经配置好的工具运行时替身装配 Runtime；用于需要在运行前设置替身的测试。
async fn runtime_with(
    fake: FakeToolRuntime,
    model: impl LlmRuntimeApi + 'static,
) -> (
    Runtime,
    ServiceLease<AgentRuntimeService>,
    FakeToolRuntime,
    loop_services::RecordingSessions,
) {
    let host = Runtime::new(tokio::runtime::Handle::current());
    publish_context(&host, TestContext::default()).await;
    publish_model(&host, model).await;
    let sessions = publish_sessions(&host).await;
    tool_services::publish_tools(&host, &fake).await;
    let context = host.context();
    context
        .plugin(
            AgentRuntimePlugin,
            Some(Arc::new(tool_execution_contracts::ToolAuthority::new())),
        )
        .await
        .unwrap();
    let runtime = context.lease::<AgentRuntimeService>().unwrap();
    (host, runtime, fake, sessions)
}

/// 装配一个带工具权限的 Loop 引擎，用于需要断言轮次明细的测试。
///
/// 直接运行 Loop 引擎拿到的是 `LoopReport`，它带有每一轮的记录（提交的工具调用数、
/// 单轮的错误）；经 Runtime 运行拿到的是 `RunReport`，没有这些明细。
///
/// 返回宿主、Loop 引擎、工具运行时替身和会话替身。宿主和 Fiber 句柄必须由调用方持有到
/// 测试结束，否则运行上下文会提前关闭。
async fn engine_with_tools(
    fake: FakeToolRuntime,
    model: impl LlmRuntimeApi + 'static,
) -> (
    Runtime,
    LoopEngine,
    FakeToolRuntime,
    loop_services::RecordingSessions,
    cordis_plugin_sdk::FiberHandle,
) {
    let host = Runtime::new(tokio::runtime::Handle::current());
    publish_model(&host, model).await;
    let sessions = publish_sessions(&host).await;
    tool_services::publish_tools(&host, &fake).await;
    // Loop 通过运行上下文查找工具运行时服务，查找前必须在这里声明它。
    let (plugin_ctx, fiber) = loop_services::loop_context(
        &host,
        InjectSpec::none()
            .require::<model_access_contracts::services::LlmRuntimeService>()
            .optional::<context_management_contracts::session::service::SessionService>()
            .optional::<tool_execution_contracts::ToolRuntimeService>(),
    )
    .await;
    let engine = LoopEngine::new()
        .with_plugin_ctx(plugin_ctx)
        .with_tool_authority(Arc::new(tool_execution_contracts::ToolAuthority::new()));
    (host, engine, fake, sessions, fiber)
}

/// 会话里的工具结果文字，按写入顺序。
///
/// 每个工具结果写入一条工具消息，所以这里的顺序就是 Loop 归集结果的顺序。运行被中断
/// 时没有下一次模型请求，工具结果仍然写入会话。
fn session_tool_results(sessions: &loop_services::RecordingSessions) -> Vec<String> {
    sessions
        .appended()
        .iter()
        .filter(|message| message.role == context_management_contracts::session::MessageRole::Tool)
        .filter_map(|message| match message.content.as_slice() {
            [context_management_contracts::session::MessageBlock::ToolResult { content, .. }] => {
                content.as_str().map(str::to_owned)
            }
            _ => None,
        })
        .collect()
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

/// 等到已经有 `count` 个调用开始执行。
async fn wait_started(fake: &FakeToolRuntime, count: usize) {
    wait_for(|| fake.started_ids().len() >= count).await;
}

/// 向 Runtime 提交一次输入，返回提交标识。
///
/// 测试通过 Runtime 的契约接口驱动一次运行：输入在 Runtime 的 worker 里执行，测试在
/// 另一个任务里观察工具运行时、放行调用或请求中断。
async fn submit(runtime: &ServiceLease<AgentRuntimeService>) -> SubmissionId {
    runtime
        .api
        .run_agent(RunAgentRequest::new(
            "s".into(),
            Prompt::text("run the tools"),
            AgentOptions::new("agent".into(), "assistant"),
        ))
        .await
        .unwrap()
        .submission_id
}

/// 等待一条提交的终态。
async fn settled(
    runtime: &ServiceLease<AgentRuntimeService>,
    submission: SubmissionId,
) -> SubmissionReport {
    runtime
        .api
        .wait_submission(&"s".into(), &submission)
        .await
        .unwrap()
}

/// 取回一条提交的运行报告；运行没有被执行时让测试失败。
async fn run_report(
    runtime: &ServiceLease<AgentRuntimeService>,
    submission: SubmissionId,
) -> RunReport {
    match settled(runtime, submission).await.outcome {
        SubmissionOutcome::Executed(report) => report,
        other => panic!("expected an executed run, got {other:?}"),
    }
}

/// 请求中断会话当前的活动运行。
async fn abort(runtime: &ServiceLease<AgentRuntimeService>) {
    runtime.api.abort(&"s".into()).await.unwrap();
}

/// SDV for `LoopEngine::tool_execution`
///
/// # Brief
/// 1. 模型返回两个可并行工具的调用，两个调用都不放行。
/// 2. 等到两个调用都已开始，此时确认没有任何调用结束。
/// 3. 放行两个调用，确认运行完成。
#[tokio::test]
async fn sdv_parallel_batch_starts_the_second_call_before_the_first_returns() {
    let seen = SeenResults::default();
    let (_host, runtime, fake, _sessions) = runtime_with_tools(tool_then_answer(
        vec![("a", "fast"), ("b", "fast")],
        seen.clone(),
    ))
    .await;
    let submission = submit(&runtime).await;

    wait_started(&fake, 2).await;
    assert_eq!(
        fake.started_ids(),
        ["a", "b"],
        "the second call must start while the first is still running"
    );
    assert_eq!(
        fake.ended_ids(),
        Vec::<String>::new(),
        "no call has returned yet"
    );

    fake.release("a");
    fake.release("b");
    let report = run_report(&runtime, submission).await;
    assert_eq!(report.outcome, LoopOutcome::Completed);
    assert_eq!(
        seen.requests()[1],
        ["fast:a", "fast:b"],
        "results reach the next request in call order"
    );
}

/// SDV for `LoopEngine::tool_execution`
///
/// # Brief
/// 1. 模型返回三个调用，中间的调用必须独占执行；三个调用都不放行。
/// 2. 确认只有第一个调用开始。
/// 3. 依次放行：每个调用开始时，前一个调用已经结束。
#[tokio::test]
async fn sdv_exclusive_call_makes_the_batch_sequential() {
    let seen = SeenResults::default();
    let (_host, runtime, fake, _sessions) = runtime_with_tools(tool_then_answer(
        vec![("a", "fast"), ("b", "solo"), ("c", "fast")],
        seen.clone(),
    ))
    .await;
    let submission = submit(&runtime).await;

    wait_started(&fake, 1).await;
    assert_eq!(
        fake.started_ids(),
        ["a"],
        "only the first call starts before it returns"
    );

    fake.release("a");
    wait_started(&fake, 2).await;
    assert_eq!(fake.started_ids(), ["a", "b"]);
    assert_eq!(
        fake.ended_ids(),
        ["a"],
        "the second call starts after the first has ended"
    );

    fake.release("b");
    wait_started(&fake, 3).await;
    assert_eq!(fake.started_ids(), ["a", "b", "c"]);
    assert_eq!(
        fake.ended_ids(),
        ["a", "b"],
        "the third call starts after the second has ended"
    );

    fake.release("c");
    let report = run_report(&runtime, submission).await;
    assert_eq!(report.outcome, LoopOutcome::Completed);
    assert_eq!(seen.requests()[1], ["fast:a", "solo:b", "fast:c"]);
}

/// SDV for `LoopEngine::tool_execution`
///
/// # Brief
/// 1. 模型返回三个调用，只有最后一个必须独占执行；三个调用都不放行。
/// 2. 确认只有第一个调用开始，而三个调用都已经准备好。
/// 3. 放行第一个调用，确认第二个调用在它结束之前没有开始。
#[tokio::test]
async fn sdv_exclusive_call_at_the_end_keeps_the_batch_sequential() {
    let seen = SeenResults::default();
    let (_host, runtime, fake, _sessions) = runtime_with_tools(tool_then_answer(
        vec![("a", "fast"), ("b", "fast"), ("c", "solo")],
        seen.clone(),
    ))
    .await;
    let submission = submit(&runtime).await;

    wait_started(&fake, 1).await;
    assert_eq!(
        fake.started_ids(),
        ["a"],
        "only the first call starts before any call returns"
    );
    assert_eq!(
        fake.prepared_ids(),
        ["a", "b", "c"],
        "the rest of the batch is prepared to decide how to run it"
    );

    // 第一个调用可以与其他调用同时执行，但批次里有一个独占调用，所以整批逐个执行：
    // 第二个调用要等第一个调用结束才开始。
    fake.release("a");
    wait_started(&fake, 2).await;
    assert_eq!(fake.started_ids(), ["a", "b"]);
    assert_eq!(
        fake.ended_ids(),
        ["a"],
        "the second call starts only after the first has ended"
    );

    fake.release("b");
    wait_started(&fake, 3).await;
    assert_eq!(
        fake.ended_ids(),
        ["a", "b"],
        "the third call starts only after the second has ended"
    );
    fake.release("c");
    let report = run_report(&runtime, submission).await;
    assert_eq!(report.outcome, LoopOutcome::Completed);
    assert_eq!(seen.requests()[1], ["fast:a", "fast:b", "solo:c"]);
}

/// SDV for `LoopEngine::tool_execution`
///
/// # Brief
/// 1. 模型返回对同一个工具的两个调用，工具运行时对第二个给出必须独占执行。
/// 2. 确认只有第一个调用开始；放行它之后第二个才开始。
#[tokio::test]
async fn sdv_execution_mode_is_resolved_per_call_not_per_tool() {
    let seen = SeenResults::default();
    // 两个调用是同一个工具；只有第二个的参数要求它独占执行。
    let calls = vec![mixed_block("a", false), mixed_block("b", true)];
    let (_host, runtime, fake, _sessions) =
        runtime_with_tools(blocks_then_answer(calls, seen.clone())).await;
    let submission = submit(&runtime).await;

    wait_started(&fake, 1).await;
    assert_eq!(
        fake.started_ids(),
        ["a"],
        "the second call must wait for the first because it is exclusive"
    );

    fake.release("a");
    wait_started(&fake, 2).await;
    assert_eq!(fake.started_ids(), ["a", "b"]);
    fake.release("b");
    let report = run_report(&runtime, submission).await;
    assert_eq!(report.outcome, LoopOutcome::Completed);
    assert_eq!(seen.requests()[1], ["mixed:a", "mixed:b"]);
}

/// 等到已经有 `count` 个调用结束。
async fn wait_ended(fake: &FakeToolRuntime, count: usize) {
    wait_for(|| fake.ended_ids().len() >= count).await;
}

/// 对 `mixed` 工具的一个调用块；`exclusive` 为真时这次调用必须独占执行。
fn mixed_block(id: &str, exclusive: bool) -> ContentBlock {
    ContentBlock::ToolUse {
        id: id.into(),
        name: "mixed".into(),
        input: if exclusive {
            serde_json::json!({ "value": id, "mode": "exclusive" })
        } else {
            serde_json::json!({ "value": id })
        },
        caller: None,
        cache_control: None,
    }
}

/// SDV for `LoopEngine::tool_execution`
///
/// # Brief
/// 1. 模型返回两个可并行工具的调用；只放行第二个调用。
/// 2. 确认第二个调用已结束，而运行还没有结束。
/// 3. 放行第一个调用，确认结果按调用顺序归集。
#[tokio::test]
async fn sdv_parallel_results_are_collected_in_call_order() {
    let seen = SeenResults::default();
    let (_host, runtime, fake, _sessions) = runtime_with_tools(tool_then_answer(
        vec![("a", "fast"), ("b", "fast")],
        seen.clone(),
    ))
    .await;
    let submission = submit(&runtime).await;

    wait_started(&fake, 2).await;
    fake.release("b");
    wait_ended(&fake, 1).await;
    assert_eq!(fake.ended_ids(), ["b"], "the second call returns first");
    assert_eq!(
        fake.ended_ids().len(),
        1,
        "the run waits for the first call before it settles the batch"
    );

    fake.release("a");
    let report = run_report(&runtime, submission).await;
    assert_eq!(report.outcome, LoopOutcome::Completed);
    assert_eq!(
        seen.requests()[1],
        ["fast:a", "fast:b"],
        "results follow call order even though the second call returned first"
    );
}

/// SDV for `LoopEngine::tool_execution`
///
/// # Brief
/// 1. 模型返回一个调用，第二次请求返回最终答复。
/// 2. 确认运行完成，结果正确，工具调用用量为 1。
#[tokio::test]
async fn sdv_single_call_runs_and_returns_its_result() {
    let seen = SeenResults::default();
    let (_host, runtime, fake, _sessions) =
        runtime_with_tools(tool_then_answer(vec![("a", "fast")], seen.clone())).await;
    let submission = submit(&runtime).await;

    wait_started(&fake, 1).await;
    fake.release("a");
    let report = run_report(&runtime, submission).await;
    assert_eq!(report.outcome, LoopOutcome::Completed);
    assert_eq!(seen.requests()[1], ["fast:a"]);
    assert_eq!(report.usage.tool_calls, 1);
    assert_eq!(
        report.turn_count, 2,
        "the run continues with a second request"
    );
}

/// SDV for `LoopEngine::tool_execution`
///
/// # Brief
/// 1. 模型返回两个调用，第一个的工具体失败，第二个成功。
/// 2. 确认第一个的结果是失败、第二个成功，本轮没有错误，运行继续并完成。
#[tokio::test]
async fn sdv_a_failed_call_does_not_affect_the_others() {
    let seen = SeenResults::default();
    let (_host, runtime, fake, _sessions) = runtime_with_tools(tool_then_answer(
        vec![("a", "fast"), ("b", "fast")],
        seen.clone(),
    ))
    .await;
    fake.fail_call("a", "boom");
    let submission = submit(&runtime).await;

    wait_started(&fake, 2).await;
    fake.release("a");
    fake.release("b");
    let report = run_report(&runtime, submission).await;
    assert_eq!(report.outcome, LoopOutcome::Completed);
    assert!(
        report.errors.is_empty(),
        "a failed tool call is a tool result, not a run error"
    );
    assert_eq!(
        report.turn_count, 2,
        "the run continues after a failed call"
    );
    // 失败说明是工具运行时错误的完整文字：契约里 `Execution` 错误的说明带固定前缀，
    // Loop 原样保留它，与改动前相同。
    assert_eq!(
        seen.requests()[1],
        ["tool execution failed: boom", "fast:b"]
    );
}

/// SDV for `LoopEngine::tool_execution`
///
/// # Brief
/// 1. 模型返回两个调用，第一个在准备阶段就被拒绝。
/// 2. 确认第一个的结果是已拒绝，第二个照常执行，本轮没有错误。
#[tokio::test]
async fn sdv_a_call_rejected_during_preparation_keeps_its_slot() {
    let seen = SeenResults::default();
    let (_host, runtime, fake, _sessions) = runtime_with_tools(tool_then_answer(
        vec![("a", "fast"), ("b", "fast")],
        seen.clone(),
    ))
    .await;
    fake.reject_during_preparation("a", "denied by the test");
    let submission = submit(&runtime).await;

    wait_started(&fake, 1).await;
    assert_eq!(
        fake.started_ids(),
        ["b"],
        "a call rejected during preparation never runs"
    );
    fake.release("b");
    let report = run_report(&runtime, submission).await;
    assert_eq!(report.outcome, LoopOutcome::Completed);
    assert!(
        report.errors.is_empty(),
        "a rejected tool call is a tool result, not a run error"
    );
    assert_eq!(seen.requests()[1], ["denied by the test", "fast:b"]);
}

/// SDV for `LoopEngine::tool_execution`
///
/// # Brief
/// 1. 模型返回三个可并行工具的调用；放行第二个调用并等它返回，其余两个未放行。
/// 2. 此时中断运行，再放行其余两个调用。
/// 3. 确认运行结果为已中断，第二个调用保留原来的结果，其余两个为已取消。
#[tokio::test]
async fn sdv_abort_during_a_parallel_batch_answers_every_call() {
    let seen = SeenResults::default();
    let (_host, runtime, fake, sessions) = runtime_with_tools(tool_then_answer(
        vec![("a", "fast"), ("b", "fast"), ("c", "fast")],
        seen.clone(),
    ))
    .await;
    let submission = submit(&runtime).await;

    wait_started(&fake, 3).await;
    fake.release("b");
    wait_ended(&fake, 1).await;
    assert_eq!(
        fake.ended_ids(),
        ["b"],
        "the second call has returned on its own"
    );

    abort(&runtime).await;
    fake.release("a");
    fake.release("c");
    let report = run_report(&runtime, submission).await;
    assert_eq!(report.outcome, LoopOutcome::Interrupted);
    // 被中断的运行没有下一次模型请求，结果从会话里读取。
    assert_eq!(
        session_tool_results(&sessions),
        [CANCELLED, "fast:b", CANCELLED],
        "the returned call keeps its result and the others are cancelled, in call order"
    );
}

/// SDV for `LoopEngine::tool_execution`
///
/// # Brief
/// 1. 模型返回三个必须独占执行的调用；第一个调用执行期间中断运行，再放行它。
/// 2. 确认运行结果为已中断，三个调用都是已取消，只有第一个调用开始过。
#[tokio::test]
async fn sdv_abort_during_a_sequential_batch_answers_every_call() {
    let seen = SeenResults::default();
    let (_host, runtime, fake, sessions) = runtime_with_tools(tool_then_answer(
        vec![("a", "solo"), ("b", "solo"), ("c", "solo")],
        seen.clone(),
    ))
    .await;
    let submission = submit(&runtime).await;

    wait_started(&fake, 1).await;
    abort(&runtime).await;
    fake.release("a");
    let report = run_report(&runtime, submission).await;
    assert_eq!(report.outcome, LoopOutcome::Interrupted);
    assert_eq!(
        fake.started_ids(),
        ["a"],
        "no call after the cancelled one starts running"
    );
    assert_eq!(
        fake.prepared_ids(),
        ["a"],
        "a call that was not prepared yet is not prepared after the run is cancelled"
    );
    assert_eq!(
        session_tool_results(&sessions),
        [CANCELLED, CANCELLED, CANCELLED],
        "every call of the batch has a result"
    );
}

/// SDV for `LoopEngine::tool_execution`
///
/// # Brief
/// 1. 模型返回两个可并行工具的调用；把第二个的准备停住，让整批停在“都已准备好”。
/// 2. 此时中断运行，再放行准备。
/// 3. 确认两个调用的工具体都没有执行，结果都是已取消。
#[tokio::test]
async fn sdv_abort_after_preparation_cancels_prepared_calls_without_running_them() {
    let seen = SeenResults::default();
    // 第二个调用的准备停在返回之前，整批因此停在“两个调用都已准备好”。
    let fake = FakeToolRuntime::new();
    fake.hold_preparation("b");
    let (_host, runtime, fake, sessions) = runtime_with(
        fake,
        tool_then_answer(vec![("a", "fast"), ("b", "fast")], seen.clone()),
    )
    .await;
    let submission = submit(&runtime).await;

    wait_for(|| fake.prepared_ids().len() >= 2).await;
    assert_eq!(
        fake.started_ids(),
        Vec::<String>::new(),
        "no call body runs while the batch is still being prepared"
    );
    abort(&runtime).await;
    fake.resume_preparation("b");

    let report = run_report(&runtime, submission).await;
    assert_eq!(report.outcome, LoopOutcome::Interrupted);
    assert_eq!(
        fake.started_ids(),
        Vec::<String>::new(),
        "prepared calls do not run their bodies once the run is cancelled"
    );
    assert_eq!(
        session_tool_results(&sessions),
        [CANCELLED, CANCELLED],
        "every prepared call is cancelled"
    );
}

/// SDV for `LoopEngine::tool_execution`
///
/// # Brief
/// 1. 模型返回两个可并行工具的调用；只放行第二个调用，等它返回，再放行第一个。
/// 2. 确认会话里的工具结果消息按调用顺序写入，都紧跟在模型回复的工具调用之后。
#[tokio::test]
async fn sdv_tool_result_messages_follow_call_order() {
    let seen = SeenResults::default();
    let (_host, runtime, fake, sessions) = runtime_with_tools(tool_then_answer(
        vec![("a", "fast"), ("b", "fast")],
        seen.clone(),
    ))
    .await;
    let submission = submit(&runtime).await;

    wait_started(&fake, 2).await;
    fake.release("b");
    wait_ended(&fake, 1).await;
    fake.release("a");
    let report = run_report(&runtime, submission).await;
    assert_eq!(report.outcome, LoopOutcome::Completed);

    let outline: Vec<String> = sessions.appended().iter().map(outline).collect();
    assert_eq!(
        outline,
        [
            "User:text",
            "Assistant:use:a",
            "Assistant:use:b",
            "Tool:result:a:false",
            "Tool:result:b:false",
            "Assistant:text",
        ],
        "tool results are written in call order, after the tool calls they answer"
    );
}

/// SDV for `LoopEngine::tool_execution`
///
/// # Brief
/// 1. 模型返回两个可并行工具的调用；只放行第二个调用，等它返回，再放行第一个。
/// 2. 确认下一次模型请求里的工具结果块按调用顺序排列。
#[tokio::test]
async fn sdv_next_request_receives_tool_results_in_call_order() {
    let seen = SeenResults::default();
    let (_host, runtime, fake, _sessions) = runtime_with_tools(tool_then_answer(
        vec![("a", "fast"), ("b", "fast")],
        seen.clone(),
    ))
    .await;
    let submission = submit(&runtime).await;

    wait_started(&fake, 2).await;
    fake.release("b");
    wait_ended(&fake, 1).await;
    fake.release("a");
    run_report(&runtime, submission).await;

    let requests = seen.requests();
    assert_eq!(
        requests.len(),
        2,
        "the run makes a second request with the tool results"
    );
    assert!(
        requests[0].is_empty(),
        "the first request carries no tool result"
    );
    assert_eq!(
        requests[1],
        ["fast:a", "fast:b"],
        "the second call returned first, but its result is still the second"
    );
}

/// 每条会话消息一行简写：角色加上各内容块的种类，便于核对写入顺序。
fn outline(message: &context_management_contracts::session::Message) -> String {
    use context_management_contracts::session::MessageBlock;
    let blocks = message
        .content
        .iter()
        .map(|block| match block {
            MessageBlock::Text(_) => "text".to_owned(),
            MessageBlock::ToolUse { id, .. } => format!("use:{}", id.0),
            MessageBlock::ToolResult {
                tool_use_id,
                is_error,
                ..
            } => format!("result:{}:{is_error}", tool_use_id.0),
            other => format!("{other:?}"),
        })
        .collect::<Vec<_>>()
        .join(",");
    format!("{:?}:{}", message.role, blocks)
}

/// SDV for `LoopEngine::tool_execution`
///
/// # Brief
/// 1. 模型返回两个可并行工具的调用；会话在写入 4 条消息之后拒绝写入。
/// 2. 确认第二个工具结果没有被写入，本轮在工具执行阶段记为出错，运行结果为失败。
#[tokio::test]
async fn sdv_a_failed_result_append_fails_the_tool_phase() {
    let seen = SeenResults::default();
    let (_host, engine, fake, sessions, _fiber) = engine_with_tools(
        FakeToolRuntime::new(),
        tool_then_answer(vec![("a", "fast"), ("b", "fast")], seen.clone()),
    )
    .await;
    // 用户输入、两个工具调用和第一个工具结果先写入，之后拒绝：被拒绝的只会是第二个结果。
    sessions.refuse_appends_after(4);
    let handle = Arc::new(engine.create(input()).unwrap());
    let running = Arc::clone(&handle);
    let task = tokio::spawn(async move { running.run().await });

    wait_started(&fake, 2).await;
    fake.release("a");
    fake.release("b");
    let report = task.await.unwrap();

    assert_eq!(report.outcome, LoopOutcome::Failed);
    assert_eq!(
        sessions.appended().len(),
        4,
        "the messages written before the failure are kept"
    );
    let turn = &report.turns[0];
    assert_eq!(
        turn.errors.len(),
        1,
        "the failed append fails the turn in the tool phase"
    );
    assert_eq!(turn.errors[0].phase, ErrorPhase::ToolExecution);
    assert_eq!(turn.errors[0].reason, LoopErrorReason::HandlerFailed);
}

/// SDV for `LoopEngine::tool_execution`
///
/// # Brief
/// 1. 模型返回三个可并行工具的调用：第一个失败，第二个因取消得到已取消，第三个成功。
/// 2. 确认本轮提交的工具调用数和整个运行的工具调用用量都是 3。
#[tokio::test]
async fn sdv_tool_call_counts_follow_the_number_of_calls() {
    let seen = SeenResults::default();
    let fake = FakeToolRuntime::new();
    fake.fail_call("a", "boom");
    let (_host, engine, fake, _sessions, _fiber) = engine_with_tools(
        fake,
        tool_then_answer(
            vec![("a", "fast"), ("b", "fast"), ("c", "fast")],
            seen.clone(),
        ),
    )
    .await;
    let handle = Arc::new(engine.create(input()).unwrap());
    let running = Arc::clone(&handle);
    let task = tokio::spawn(async move { running.run().await });

    wait_started(&fake, 3).await;
    // 第一个调用返回失败；随后运行被中断，第二个调用因取消结算，第三个调用的工具体不运行。
    fake.release("a");
    wait_ended(&fake, 1).await;
    handle.abort();
    fake.release("b");
    fake.release("c");
    let report = task.await.unwrap();

    assert_eq!(report.outcome, LoopOutcome::Interrupted);
    assert_eq!(
        report.turns[0].tools_submitted, 3,
        "the turn counts every call the model asked for"
    );
    assert_eq!(
        report.usage.tool_calls, 3,
        "the run counts every call, whatever its result"
    );
}

/// SDV for `LoopEngine::tool_execution`
///
/// # Brief
/// 1. 不给 Loop 工具权限；模型返回两个工具调用。
/// 2. 确认两个调用都被拒绝，结果按调用顺序归集，运行照常完成。
#[tokio::test]
async fn sdv_without_tool_authority_every_call_is_rejected() {
    let seen = SeenResults::default();
    let host = Runtime::new(tokio::runtime::Handle::current());
    publish_context(&host, TestContext::default()).await;
    publish_model(
        &host,
        tool_then_answer(vec![("a", "fast"), ("b", "fast")], seen.clone()),
    )
    .await;
    let context = host.context();
    context.plugin(AgentRuntimePlugin, None).await.unwrap();
    let runtime = context.lease::<AgentRuntimeService>().unwrap();

    let submission = submit(&runtime).await;
    let report = run_report(&runtime, submission).await;
    assert_eq!(report.outcome, LoopOutcome::Completed);
    assert!(
        report.errors.is_empty(),
        "a rejected call is a tool result, not a run error"
    );
    assert_eq!(report.usage.tool_calls, 2);
    assert_eq!(
        seen.requests()[1],
        ["unsupported tool", "unsupported tool"],
        "every call is rejected in call order"
    );
}

/// SDV for `LoopEngine::tool_execution`
///
/// # Brief
/// 1. 注入工具权限，但让工具运行时的准备整体返回“不可用”；模型返回两个调用。
/// 2. 确认每个调用都记为工具运行时不可用，运行不 panic，结果按调用顺序归集。
#[tokio::test]
async fn sdv_an_unavailable_runtime_answers_every_call_as_unavailable() {
    let seen = SeenResults::default();
    let fake = FakeToolRuntime::new();
    fake.fail_preparation();
    let (_host, runtime, _fake, _sessions) = runtime_with(
        fake,
        tool_then_answer(vec![("a", "fast"), ("b", "fast")], seen.clone()),
    )
    .await;
    let submission = submit(&runtime).await;

    let report = run_report(&runtime, submission).await;
    assert_eq!(report.outcome, LoopOutcome::Completed);
    assert!(
        report.errors.is_empty(),
        "an unavailable tool runtime answers each call, it does not fail the run"
    );
    assert_eq!(
        seen.requests()[1],
        ["tool runtime is unavailable", "tool runtime is unavailable"]
    );
}

/// SDV for `LoopEngine::tool_execution`
///
/// # Brief
/// 1. 让工具运行时对执行方式的查询出错；模型返回两个可以并行的调用。
/// 2. 确认查询出错时整批逐个执行，两个调用都照常执行并返回各自的结果。
#[tokio::test]
async fn sdv_a_failed_mode_query_keeps_the_batch_sequential_and_still_runs_the_call() {
    let seen = SeenResults::default();
    let fake = FakeToolRuntime::new();
    fake.fail_mode_query();
    let (_host, runtime, fake, _sessions) = runtime_with(
        fake,
        tool_then_answer(vec![("a", "fast"), ("b", "fast")], seen.clone()),
    )
    .await;
    let submission = submit(&runtime).await;

    wait_started(&fake, 1).await;
    assert_eq!(
        fake.started_ids(),
        ["a"],
        "a call whose execution mode is unknown is not run alongside others"
    );
    fake.release("a");
    wait_started(&fake, 2).await;
    fake.release("b");
    let report = run_report(&runtime, submission).await;
    assert_eq!(report.outcome, LoopOutcome::Completed);
    assert_eq!(
        seen.requests()[1],
        ["fast:a", "fast:b"],
        "the call keeps its own preparation and returns its own result"
    );
}

/// SDV for `LoopEngine::tool_execution`
///
/// # Brief
/// 1. 模型返回两个可并行工具的调用；把第二个的准备停住，让第一个调用已经准备好。
/// 2. 此时中断运行，再放行准备：第二个调用的准备在运行已取消后继续，Tool Runtime
///    直接给出“调用没有启动、运行已取消”的结果。
/// 3. 确认第二个调用的结果是已取消，不是已拒绝；它的工具体没有执行。
#[tokio::test]
async fn sdv_a_call_cancelled_before_it_starts_is_reported_as_cancelled() {
    let seen = SeenResults::default();
    // 第二个调用的准备停在返回之前；整批因此停在“第一个已准备好，第二个准备中”。
    let fake = FakeToolRuntime::new();
    fake.hold_preparation("b");
    let (_host, runtime, fake, sessions) = runtime_with(
        fake,
        tool_then_answer(vec![("a", "fast"), ("b", "fast")], seen.clone()),
    )
    .await;
    let submission = submit(&runtime).await;

    wait_for(|| fake.prepared_ids().len() >= 2).await;
    abort(&runtime).await;
    fake.resume_preparation("b");
    run_report(&runtime, submission).await;

    assert_eq!(
        fake.started_ids(),
        Vec::<String>::new(),
        "no call body runs once the run is cancelled"
    );
    assert_eq!(
        session_tool_results(&sessions),
        [CANCELLED, CANCELLED],
        "a call that the tool runtime reports as cancelled before it started is cancelled, not rejected"
    );
}
