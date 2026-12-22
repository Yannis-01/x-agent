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
use codeagent_plugin_agent_runtime::v2::loop_runtime::*;
use context_management_contracts::session::MessageExt;
use context_management_contracts::session::{Message, MessageBlock};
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
use tool_services::{CallEvent, FakeToolRuntime};

/// 等待工具运行时的最长时间；超过它说明被测行为没有发生，测试失败而不是挂住。
const WAIT: std::time::Duration = std::time::Duration::from_secs(5);

/// 直接运行 Loop 引擎时使用的一次运行输入。
///
/// 调用工具需要有效的调用方身份，所以这里必须带上 Agent 标识；经 Runtime 运行时，
/// Runtime 会从 `AgentOptions` 里填好它。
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
    let context_api = TestContext::default();
    publish_context(&host, context_api.clone()).await;
    publish_model(&host, model).await;
    let sessions = publish_sessions(&host).await;
    // 请求上下文按会话已写入的消息装配，与生产的上下文插件一致。
    context_api.attach_sessions(&sessions);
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
    loop_services::publish_session_context(&host, &sessions).await;
    tool_services::publish_tools(&host, &fake).await;
    // Loop 通过运行上下文查找工具运行时服务，查找前必须在这里声明它。
    let (plugin_ctx, fiber) = loop_services::loop_context(
        &host,
        InjectSpec::none()
            .require::<model_access_contracts::services::LlmRuntimeService>()
            .require::<loop_services::ContextService>()
            .require::<context_management_contracts::session::service::SessionService>()
            .optional::<tool_execution_contracts::ToolRuntimeService>(),
    )
    .await;
    let engine = LoopEngine::new()
        .with_plugin_ctx(plugin_ctx)
        .with_tool_authority(Arc::new(tool_execution_contracts::ToolAuthority::new()));
    (host, engine, fake, sessions, fiber)
}

/// 装配一个带工具权限的 Loop 引擎，并返回可以撤下工具运行时服务的句柄。
///
/// 用于需要在使用过程中撤下工具运行时服务的测试。
///
/// 返回宿主、Loop 引擎、工具运行时替身、会话替身、运行上下文的 Fiber 句柄和已发布的
/// 工具运行时服务。宿主和 Fiber 句柄必须由调用方持有到测试结束。
async fn engine_with_withdrawable_tools(
    fake: FakeToolRuntime,
    model: impl LlmRuntimeApi + 'static,
) -> (
    Runtime,
    LoopEngine,
    FakeToolRuntime,
    loop_services::RecordingSessions,
    cordis_plugin_sdk::FiberHandle,
    tool_services::PublishedTools,
) {
    let host = Runtime::new(tokio::runtime::Handle::current());
    publish_model(&host, model).await;
    let sessions = publish_sessions(&host).await;
    loop_services::publish_session_context(&host, &sessions).await;
    let tools = tool_services::publish_withdrawable_tools(&host, &fake).await;
    // Loop 通过运行上下文查找工具运行时服务，查找前必须在这里声明它。
    let (plugin_ctx, fiber) = loop_services::loop_context(
        &host,
        InjectSpec::none()
            .require::<model_access_contracts::services::LlmRuntimeService>()
            .require::<loop_services::ContextService>()
            .require::<context_management_contracts::session::service::SessionService>()
            .optional::<tool_execution_contracts::ToolRuntimeService>(),
    )
    .await;
    let engine = LoopEngine::new()
        .with_plugin_ctx(plugin_ctx)
        .with_tool_authority(Arc::new(tool_execution_contracts::ToolAuthority::new()));
    (host, engine, fake, sessions, fiber, tools)
}

/// 记录每一轮归集到的工具结果，按轮次先后排列。
///
/// 工具结果写在 `LoopPayload.turn.tool_results` 里，运行报告不携带它；结算钩子在轮次
/// 结算之前运行，可以从那里读到本轮的结果。
#[derive(Clone, Default)]
struct TurnResults(Arc<Mutex<Vec<Vec<ToolResult>>>>);

impl TurnResults {
    /// 按轮次先后返回每一轮的工具结果。
    fn turns(&self) -> Vec<Vec<ToolResult>> {
        self.0.lock().unwrap().clone()
    }
}

impl LoopExtension for TurnResults {
    fn finalize<'a>(&'a self, ctx: &'a mut LoopContext) -> HookFuture<'a, ()> {
        Box::pin(async move {
            self.0.lock().unwrap().push(
                ctx.tool_results()
                    .expect("the turn is settled when finalize runs"),
            );
            Ok(())
        })
    }
}

/// 一次直接运行的 Loop 引擎：在独立任务里运行，供测试在运行期间观察和放行。
struct RunningLoop {
    /// 运行中的任务的句柄；等待它得到运行报告。
    task: tokio::task::JoinHandle<LoopReport>,
    /// 记录每一轮工具结果的扩展。
    results: TurnResults,
}

impl RunningLoop {
    /// 返回记录每一轮工具结果的扩展。
    fn results(&self) -> TurnResults {
        self.results.clone()
    }

    /// 等待运行结束，返回运行报告。
    async fn report(self) -> LoopReport {
        self.task.await.unwrap()
    }
}

/// 用 Loop 引擎创建句柄并在独立任务里开始运行。
///
/// 运行的输入是 [`input`]。引擎会注册一个记录每轮工具结果的扩展，测试通过返回值的
/// `results` 读取它们。
fn start(engine: LoopEngine) -> (Arc<DefaultLoopHandle>, RunningLoop) {
    let results = TurnResults::default();
    let handle = Arc::new(
        engine
            .with_extension(Arc::new(results.clone()))
            .create(input())
            .unwrap(),
    );
    let running = Arc::clone(&handle);
    let task = tokio::spawn(async move { running.run().await });
    (handle, RunningLoop { task, results })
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

/// SDV for `LoopEngine::tool_execution`
///
/// # Brief
/// 1. 模型返回两个可并行工具的调用，两个调用都不放行。
/// 2. 等到两个调用都已开始，此时确认没有任何调用结束。
/// 3. 放行两个调用，确认运行完成。
#[tokio::test]
async fn sdv_parallel_batch_starts_the_second_call_before_the_first_returns() {
    let seen = SeenResults::default();
    let (_host, engine, fake, _sessions, _fiber) = engine_with_tools(
        FakeToolRuntime::new(),
        tool_then_answer(vec![("a", "fast"), ("b", "fast")], seen.clone()),
    )
    .await;
    let (_handle, running) = start(engine);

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
    let results = running.results();
    let report = running.report().await;
    assert_eq!(report.outcome, LoopOutcome::Completed);
    assert_eq!(
        results.turns()[0],
        [
            ToolResult::Completed("fast:a".into()),
            ToolResult::Completed("fast:b".into())
        ]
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
    let (_host, engine, fake, _sessions, _fiber) = engine_with_tools(
        FakeToolRuntime::new(),
        tool_then_answer(vec![("a", "fast"), ("b", "fast")], seen.clone()),
    )
    .await;
    let (_handle, running) = start(engine);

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
    let results = running.results();
    let report = running.report().await;
    assert_eq!(report.outcome, LoopOutcome::Completed);
    assert_eq!(
        results.turns()[0],
        [
            ToolResult::Completed("fast:a".into()),
            ToolResult::Completed("fast:b".into())
        ],
        "results follow call order even though the second call returned first"
    );
}

/// SDV for `LoopEngine::tool_execution`
///
/// # Brief
/// 1. 模型返回一个调用，第二次请求返回最终答复。
/// 2. 确认运行完成，第一轮的工具结果是这个调用的结果，工具调用用量为 1。
#[tokio::test]
async fn sdv_single_call_runs_and_returns_its_result() {
    let seen = SeenResults::default();
    let (_host, engine, fake, _sessions, _fiber) = engine_with_tools(
        FakeToolRuntime::new(),
        tool_then_answer(vec![("a", "fast")], seen.clone()),
    )
    .await;
    let (_handle, running) = start(engine);

    wait_started(&fake, 1).await;
    fake.release("a");
    let results = running.results();
    let report = running.report().await;
    assert_eq!(report.outcome, LoopOutcome::Completed);
    assert_eq!(results.turns()[0], [ToolResult::Completed("fast:a".into())]);
    assert_eq!(report.usage.tool_calls, 1);
    assert_eq!(
        report.turns.len(),
        2,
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
    let fake = FakeToolRuntime::new();
    fake.fail_call("a", "boom");
    let (_host, engine, fake, _sessions, _fiber) = engine_with_tools(
        fake,
        tool_then_answer(vec![("a", "fast"), ("b", "fast")], seen),
    )
    .await;
    let (_handle, running) = start(engine);

    wait_started(&fake, 2).await;
    fake.release("a");
    fake.release("b");
    let results = running.results();
    let report = running.report().await;
    assert_eq!(report.outcome, LoopOutcome::Completed);
    assert_eq!(
        results.turns()[0],
        [
            ToolResult::Failed {
                kind: ToolFailureKind::Execution,
                detail: "tool execution failed: boom".into()
            },
            ToolResult::Completed("fast:b".into())
        ]
    );
    assert!(
        report.turns[0].errors.is_empty(),
        "a failed tool call is a tool result, not a turn error"
    );
    assert_eq!(
        report.turns.len(),
        2,
        "the run continues after a failed call"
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
    let fake = FakeToolRuntime::new();
    fake.reject_during_preparation("a", "denied by the test");
    let (_host, engine, fake, _sessions, _fiber) = engine_with_tools(
        fake,
        tool_then_answer(vec![("a", "fast"), ("b", "fast")], seen),
    )
    .await;
    let (_handle, running) = start(engine);

    wait_started(&fake, 1).await;
    assert_eq!(
        fake.started_ids(),
        ["b"],
        "a call rejected during preparation never runs"
    );
    fake.release("b");
    let results = running.results();
    let report = running.report().await;
    assert_eq!(report.outcome, LoopOutcome::Completed);
    assert_eq!(
        results.turns()[0],
        [
            ToolResult::Rejected {
                reason: "denied by the test".into(),
                code: None
            },
            ToolResult::Completed("fast:b".into())
        ]
    );
    assert!(
        report.turns[0].errors.is_empty(),
        "a rejected tool call is a tool result, not a turn error"
    );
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
    let (_host, engine, fake, _sessions, _fiber) = engine_with_tools(
        FakeToolRuntime::new(),
        tool_then_answer(
            vec![("a", "fast"), ("b", "fast"), ("c", "fast")],
            seen.clone(),
        ),
    )
    .await;
    let (handle, running) = start(engine);

    wait_started(&fake, 3).await;
    fake.release("b");
    wait_ended(&fake, 1).await;
    assert_eq!(
        fake.ended_ids(),
        ["b"],
        "the second call has returned on its own"
    );

    handle.abort();
    fake.release("a");
    fake.release("c");
    let results = running.results();
    let report = running.report().await;
    assert_eq!(report.outcome, LoopOutcome::Interrupted);
    assert_eq!(
        results.turns()[0],
        [
            ToolResult::Cancelled,
            ToolResult::Completed("fast:b".into()),
            ToolResult::Cancelled,
        ],
        "the returned call keeps its result and the others are cancelled, in call order"
    );
}

/// SDV for `LoopEngine::tool_execution`
///
/// # Brief
/// 1. 模型返回三个必须独占执行的调用；第一个调用执行期间中断运行，再放行它。
/// 2. 确认运行结果为已中断，三个调用都是已取消，只有第一个调用开始过、准备过。
#[tokio::test]
async fn sdv_abort_during_a_sequential_batch_answers_every_call() {
    let seen = SeenResults::default();
    let (_host, engine, fake, _sessions, _fiber) = engine_with_tools(
        FakeToolRuntime::new(),
        tool_then_answer(
            vec![("a", "solo"), ("b", "solo"), ("c", "solo")],
            seen.clone(),
        ),
    )
    .await;
    let (handle, running) = start(engine);

    wait_started(&fake, 1).await;
    handle.abort();
    fake.release("a");
    let results = running.results();
    let report = running.report().await;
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
        results.turns()[0],
        [
            ToolResult::Cancelled,
            ToolResult::Cancelled,
            ToolResult::Cancelled
        ],
        "every call of the batch has a result"
    );
}

/// SDV for `LoopEngine::tool_execution`
///
/// # Brief
/// 1. 模型返回两个可并行工具的调用；让两个调用的执行都停在“已收到、尚未开始”处。
/// 2. 等到两个调用的准备都已返回，并且没有任何调用开始执行，此时中断运行。
/// 3. 放行两个调用的执行，确认它们的工具体都没有执行，结果都是已取消。
#[tokio::test]
async fn sdv_abort_after_preparation_cancels_prepared_calls_without_running_them() {
    let seen = SeenResults::default();
    let fake = FakeToolRuntime::new();
    // 两个调用的执行都停在开始之前，整批因此停在“准备都已返回，还没有调用开始执行”。
    fake.hold_invocation("a");
    fake.hold_invocation("b");
    let (_host, engine, fake, _sessions, _fiber) = engine_with_tools(
        fake,
        tool_then_answer(vec![("a", "fast"), ("b", "fast")], seen.clone()),
    )
    .await;
    let (handle, running) = start(engine);

    // 认定时点的方式：一个调用收到执行，说明它的准备已经返回；两个调用都收到执行，
    // 说明两个调用的准备都已返回。此时替身没有记录到任何“已开始”。
    wait_for(|| fake.invoked_ids().len() >= 2).await;
    assert_eq!(fake.invoked_ids(), ["a", "b"]);
    assert_eq!(
        fake.started_ids(),
        Vec::<String>::new(),
        "no call has started running when the run is aborted"
    );

    handle.abort();
    fake.resume_invocation("a");
    fake.resume_invocation("b");

    let results = running.results();
    let report = running.report().await;
    assert_eq!(report.outcome, LoopOutcome::Interrupted);
    assert_eq!(
        fake.started_ids(),
        Vec::<String>::new(),
        "prepared calls do not run their bodies once the run is cancelled"
    );
    assert_eq!(
        results.turns()[0],
        [ToolResult::Cancelled, ToolResult::Cancelled],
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

/// 消息类型的名字：`User` / `Assistant` / `Tool`，其余类型原样写出变体名。
fn kind(message: &Message) -> &'static str {
    match message {
        Message::System(_) => "System",
        Message::User(_) => "User",
        Message::Assistant(_) => "Assistant",
        Message::Tool(_) => "Tool",
        Message::Attachment(_) => "Attachment",
        Message::Extension(_) => "Extension",
        Message::CompactBoundary(_) => "CompactBoundary",
        Message::RevertBoundary(_) => "RevertBoundary",
    }
}

/// 每条会话消息一行简写：角色加上各内容块的种类，便于核对写入顺序。
fn outline(message: &context_management_contracts::session::Message) -> String {
    let blocks = message
        .blocks()
        .iter()
        .map(|block| match block {
            MessageBlock::Text { text: _ } => "text".to_owned(),
            MessageBlock::ToolUse { id, .. } => format!("use:{}", id.as_str()),
            MessageBlock::ToolResult {
                tool_use_id,
                is_error,
                ..
            } => format!("result:{}:{is_error}", tool_use_id.as_str()),
            other => format!("{other:?}"),
        })
        .collect::<Vec<_>>()
        .join(",");
    format!("{}:{}", kind(message), blocks)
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
    publish_model(
        &host,
        tool_then_answer(vec![("a", "fast"), ("b", "fast")], seen.clone()),
    )
    .await;
    let sessions = publish_sessions(&host).await;
    loop_services::publish_session_context(&host, &sessions).await;
    let (plugin_ctx, _fiber) = loop_services::loop_context(
        &host,
        InjectSpec::none()
            .require::<model_access_contracts::services::LlmRuntimeService>()
            .require::<loop_services::ContextService>()
            .require::<context_management_contracts::session::service::SessionService>(),
    )
    .await;
    // 不绑定工具权限域：Loop 不访问工具运行时，每个调用都按不支持的工具拒绝。
    let engine = LoopEngine::new().with_plugin_ctx(plugin_ctx);
    let (_handle, running) = start(engine);

    let results = running.results();
    let report = running.report().await;
    assert_eq!(report.outcome, LoopOutcome::Completed);
    assert_eq!(
        results.turns()[0],
        [
            ToolResult::Rejected {
                reason: "unsupported tool".into(),
                code: Some("runtime_unavailable".into()),
            },
            ToolResult::Rejected {
                reason: "unsupported tool".into(),
                code: Some("runtime_unavailable".into()),
            }
        ],
        "every call is rejected in call order"
    );
    assert!(
        report.turns[0].errors.is_empty(),
        "a rejected call is a tool result, not a turn error"
    );
    assert_eq!(report.usage.tool_calls, 2);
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
    let (_host, engine, fake, _sessions, _fiber) = engine_with_tools(
        fake,
        tool_then_answer(vec![("a", "fast"), ("b", "fast")], seen.clone()),
    )
    .await;
    let (_handle, running) = start(engine);

    let results = running.results();
    let report = running.report().await;
    assert_eq!(report.outcome, LoopOutcome::Completed);
    assert_eq!(
        results.turns()[0],
        [
            ToolResult::Failed {
                kind: ToolFailureKind::Unavailable,
                detail: "tool runtime is unavailable".into(),
            },
            ToolResult::Failed {
                kind: ToolFailureKind::Unavailable,
                detail: "tool runtime is unavailable".into(),
            }
        ],
        "every call is answered as unavailable, in call order"
    );
    assert!(
        report.turns[0].errors.is_empty(),
        "an unavailable tool runtime answers each call, it does not fail the run"
    );
    assert_eq!(
        fake.preparations(),
        2,
        "the backend reporting one call as unavailable does not stop the next call from being prepared"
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
    let (_host, engine, fake, _sessions, _fiber) = engine_with_tools(
        fake,
        tool_then_answer(vec![("a", "fast"), ("b", "fast")], seen.clone()),
    )
    .await;
    let (_handle, running) = start(engine);

    wait_started(&fake, 1).await;
    assert_eq!(
        fake.started_ids(),
        ["a"],
        "a call whose execution mode is unknown is not run alongside others"
    );
    fake.release("a");
    wait_started(&fake, 2).await;
    fake.release("b");
    let results = running.results();
    let report = running.report().await;
    assert_eq!(report.outcome, LoopOutcome::Completed);
    assert_eq!(
        results.turns()[0],
        [
            ToolResult::Completed("fast:a".into()),
            ToolResult::Completed("fast:b".into())
        ],
        "the call keeps its own preparation and returns its own result"
    );
}

/// SDV for `LoopEngine::tool_execution`
///
/// # Brief
/// 1. 模型返回两个可并行工具的调用；把第二个的准备停住，让第一个调用已经准备好。
/// 2. 此时中断运行，再放行准备：第二个调用的准备在运行已取消后继续，Tool Runtime
///    在准备阶段直接给出“调用没有启动、运行已取消”的结果，不经过执行。
/// 3. 确认第二个调用的结果是已取消，不是已拒绝；它在准备阶段就得到了结果，没有经过执行。
#[tokio::test]
async fn sdv_a_call_cancelled_before_it_starts_is_reported_as_cancelled() {
    let seen = SeenResults::default();
    // 第二个调用的准备停在返回之前；整批因此停在“第一个已准备好，第二个准备中”。
    let fake = FakeToolRuntime::new();
    fake.hold_preparation("b");
    let (_host, engine, fake, _sessions, _fiber) = engine_with_tools(
        fake,
        tool_then_answer(vec![("a", "fast"), ("b", "fast")], seen.clone()),
    )
    .await;
    let (handle, running) = start(engine);

    wait_for(|| fake.prepared_ids().len() >= 2).await;
    handle.abort();
    fake.resume_preparation("b");
    let results = running.results();
    let report = running.report().await;

    assert_eq!(report.outcome, LoopOutcome::Interrupted);
    // 第二个调用在准备阶段就直接得到了结果：替身记录了“准备时已确定结果”，
    // 没有记录它收到执行，也没有记录它的工具体开始执行。
    assert_eq!(
        fake.events_of("b"),
        [CallEvent::Prepared, CallEvent::Settled],
        "the second call is settled by its preparation and never reaches invoke"
    );
    assert_eq!(
        results.turns()[0],
        [ToolResult::Cancelled, ToolResult::Cancelled],
        "a call that the tool runtime reports as cancelled before it started is cancelled, not rejected"
    );
}

/// SDV for `LoopEngine::tool_execution`
///
/// # Brief
/// 1. 模型返回三个必须独占执行的调用，三个调用都不放行。
/// 2. 确认放行前只有第一个调用被准备和开始。
/// 3. 放行第一个调用，确认第二个调用是在第一个调用结束之后才开始准备的。
#[tokio::test]
async fn sdv_a_batch_of_only_exclusive_calls_is_prepared_one_at_a_time() {
    let seen = SeenResults::default();
    let (_host, engine, fake, _sessions, _fiber) = engine_with_tools(
        FakeToolRuntime::new(),
        tool_then_answer(
            vec![("a", "solo"), ("b", "solo"), ("c", "solo")],
            seen.clone(),
        ),
    )
    .await;
    let (_handle, running) = start(engine);

    wait_started(&fake, 1).await;
    assert_eq!(
        fake.prepared_ids(),
        ["a"],
        "a batch of only exclusive calls is prepared one call at a time"
    );
    assert_eq!(fake.started_ids(), ["a"]);

    fake.release("a");
    wait_started(&fake, 2).await;
    let events = fake.events();
    let first_ended = position(&events, "a", CallEvent::Ended);
    let second_prepared = position(&events, "b", CallEvent::Prepared);
    assert!(
        first_ended < second_prepared,
        "the second call is prepared only after the first has ended: {events:?}"
    );
    assert_eq!(fake.prepared_ids(), ["a", "b"]);
    assert_eq!(fake.ended_ids(), ["a"]);

    fake.release("b");
    wait_started(&fake, 3).await;
    fake.release("c");
    let results = running.results();
    let report = running.report().await;
    assert_eq!(report.outcome, LoopOutcome::Completed);
    assert_eq!(
        results.turns()[0],
        [
            ToolResult::Completed("solo:a".into()),
            ToolResult::Completed("solo:b".into()),
            ToolResult::Completed("solo:c".into())
        ]
    );
}

/// SDV for `LoopEngine::tool_execution`
///
/// # Brief
/// 1. 模型只返回一个必须独占执行的调用，第二次请求返回最终答复。
/// 2. 确认运行完成，第一轮的工具结果是这个调用的结果，工具调用用量为 1。
#[tokio::test]
async fn sdv_a_single_exclusive_call_runs_and_returns_its_result() {
    let seen = SeenResults::default();
    let (_host, engine, fake, _sessions, _fiber) = engine_with_tools(
        FakeToolRuntime::new(),
        tool_then_answer(vec![("a", "solo")], seen.clone()),
    )
    .await;
    let (_handle, running) = start(engine);

    wait_started(&fake, 1).await;
    fake.release("a");
    let results = running.results();
    let report = running.report().await;
    assert_eq!(report.outcome, LoopOutcome::Completed);
    assert_eq!(results.turns()[0], [ToolResult::Completed("solo:a".into())]);
    assert_eq!(report.usage.tool_calls, 1);
    assert_eq!(
        report.turns.len(),
        2,
        "the run continues with a second request"
    );
}

/// SDV for `LoopEngine::tool_execution`
///
/// # Brief
/// 1. 模型返回三个调用，最后一个必须独占执行；替身让第一个调用在准备时直接被拒绝。
/// 2. 确认放行前只有第二个调用开始，第一个调用不参与判定。
/// 3. 放行第二个调用，确认最后一个调用在第二个调用结束之前没有开始。
#[tokio::test]
async fn sdv_a_rejected_first_call_does_not_hide_an_exclusive_call_later_in_the_batch() {
    let seen = SeenResults::default();
    let fake = FakeToolRuntime::new();
    fake.reject_during_preparation("a", "denied by the test");
    let (_host, engine, fake, _sessions, _fiber) = engine_with_tools(
        fake,
        tool_then_answer(
            vec![("a", "fast"), ("b", "fast"), ("c", "solo")],
            seen.clone(),
        ),
    )
    .await;
    let (_handle, running) = start(engine);

    wait_started(&fake, 1).await;
    assert_eq!(
        fake.started_ids(),
        ["b"],
        "the rejected call never runs, and the batch stays sequential"
    );

    fake.release("b");
    wait_started(&fake, 2).await;
    assert_eq!(fake.started_ids(), ["b", "c"]);
    assert_eq!(
        fake.ended_ids(),
        ["b"],
        "the exclusive call starts only after the previous call has ended"
    );

    fake.release("c");
    let results = running.results();
    let report = running.report().await;
    assert_eq!(report.outcome, LoopOutcome::Completed);
    assert_eq!(
        results.turns()[0],
        [
            ToolResult::Rejected {
                reason: "denied by the test".into(),
                code: None
            },
            ToolResult::Completed("fast:b".into()),
            ToolResult::Completed("solo:c".into())
        ]
    );
}

/// SDV for `LoopEngine::tool_execution`
///
/// # Brief
/// 1. 模型返回三个可并行工具的调用；把最后一个调用的准备停在返回之前，让前两个调用
///    已经准备好。
/// 2. 等到三个调用的准备都已收到，撤下工具运行时服务，再放行最后一个调用的准备。
/// 3. 确认三个调用都没有被执行，都按执行失败结算，运行不因阶段出错而失败。
///
/// # 构造方式
///
/// 这里停住的是调用的准备，不是执行。调用一旦收到执行，执行就不再经过服务查找，撤下
/// 服务管不到它；只有“已经准备好、还没有收到执行”的调用，才会在执行之前查找服务失败。
#[tokio::test]
async fn sdv_a_prepared_call_is_not_executed_after_the_service_is_withdrawn() {
    let seen = SeenResults::default();
    let fake = FakeToolRuntime::new();
    // 只停住最后一个调用的准备：编排按顺序准备调用，前两个的准备此时已经返回。
    fake.hold_preparation("c");
    let (_host, engine, fake, _sessions, _fiber, tools) = engine_with_withdrawable_tools(
        fake,
        tool_then_answer(
            vec![("a", "fast"), ("b", "fast"), ("c", "fast")],
            seen.clone(),
        ),
    )
    .await;
    let (_handle, running) = start(engine);

    // 认定时点的方式：三个调用的准备都已收到，并且还没有任何调用收到执行。
    wait_for(|| fake.prepared_ids().len() >= 3).await;
    assert_eq!(
        fake.invoked_ids(),
        Vec::<String>::new(),
        "no call has been handed over for execution when the service is withdrawn"
    );
    tools.withdraw();
    fake.resume_preparation("c");

    let results = running.results();
    let report = running.report().await;
    let unavailable = || ToolResult::Failed {
        kind: ToolFailureKind::Unavailable,
        detail: "tool runtime is unavailable".into(),
    };
    assert_eq!(
        fake.started_ids(),
        Vec::<String>::new(),
        "no call body runs once the service is withdrawn"
    );
    assert_eq!(
        results.turns()[0],
        [unavailable(), unavailable(), unavailable()],
        "a call that was prepared but not executed is settled as a failed execution"
    );
    assert_eq!(report.outcome, LoopOutcome::Completed);
    assert!(
        report.turns[0].errors.is_empty(),
        "a withdrawn service answers each call, it does not fail the turn"
    );
}

/// SDV for `LoopEngine::tool_execution`
///
/// # Brief
/// 1. 在运行开始之前撤下工具运行时服务；模型返回两个可并行工具的调用。
/// 2. 确认两个调用都按不支持的工具拒绝，替身没有收到任何准备，运行不因阶段出错而失败。
#[tokio::test]
async fn sdv_a_withdrawn_service_rejects_every_call_as_unsupported() {
    let seen = SeenResults::default();
    let (_host, engine, fake, _sessions, _fiber, tools) = engine_with_withdrawable_tools(
        FakeToolRuntime::new(),
        tool_then_answer(vec![("a", "fast"), ("b", "fast")], seen.clone()),
    )
    .await;
    tools.withdraw();
    let (_handle, running) = start(engine);

    let results = running.results();
    let report = running.report().await;
    assert_eq!(
        fake.prepared_ids(),
        Vec::<String>::new(),
        "no call reaches the tool runtime once its service is withdrawn"
    );
    assert_eq!(
        results.turns()[0],
        [
            ToolResult::Rejected {
                reason: "unsupported tool".into(),
                code: Some("runtime_unavailable".into()),
            },
            ToolResult::Rejected {
                reason: "unsupported tool".into(),
                code: Some("runtime_unavailable".into()),
            }
        ],
        "a call prepared after the service was withdrawn is rejected as an unsupported tool"
    );
    assert_eq!(report.outcome, LoopOutcome::Completed);
    assert!(
        report.turns[0].errors.is_empty(),
        "a withdrawn service answers each call, it does not fail the turn"
    );
}

/// 返回某个调用的某种经过在事件日志里的位置；日志里没有这个经过时让测试失败。
fn position(events: &[(String, CallEvent)], id: &str, event: CallEvent) -> usize {
    events
        .iter()
        .position(|(seen, kind)| seen == id && *kind == event)
        .unwrap_or_else(|| panic!("no {event:?} event for call {id} in {events:?}"))
}

/// SDV for `LoopEngine::tool_execution`
///
/// # Brief
/// 1. 模型返回一个独占调用；它开始执行后中止运行，并且一直不放行它。这个调用不响应
///    取消令牌，工具运行时自己不会按取消结算它。
/// 2. 确认循环没有等待这个调用：运行在 1 秒内以已中断结束，这个调用记为结果未知，工具
///    运行里它没有结束。
#[tokio::test]
async fn sdv_abort_does_not_wait_for_a_running_call() {
    let seen = SeenResults::default();
    let fake = FakeToolRuntime::new();
    fake.ignore_cancellation("a");
    let (_host, engine, fake, _sessions, _fiber) =
        engine_with_tools(fake, tool_then_answer(vec![("a", "solo")], seen.clone())).await;
    let (handle, running) = start(engine);

    wait_started(&fake, 1).await;
    handle.abort();
    // 不放行 a：循环只能靠取消结束对它的等待。
    let results = running.results();
    let report = tokio::time::timeout(std::time::Duration::from_secs(1), running.report())
        .await
        .expect("the loop waited for the running call after the abort");

    assert_eq!(report.outcome, LoopOutcome::Interrupted);
    assert_eq!(
        results.turns()[0],
        [ToolResult::OutcomeUnknown],
        "the abandoned call has an unknown outcome"
    );
    // 循环放弃了等待：替身没有返回，所以没有记录“已结束”。
    assert_eq!(
        fake.events_of("a"),
        [CallEvent::Prepared, CallEvent::Invoked, CallEvent::Started]
    );
}

/// SDV for `LoopEngine::finalize`
///
/// # Brief
/// 1. 模型返回一个独占调用；它开始执行后中止运行，并且一直不放行它。
/// 2. 确认会话里先写被取消的工具结果，再写终止说明；该轮记为未成功，运行结果为被中断。
#[tokio::test]
async fn sdv_an_aborted_run_writes_tool_results_then_the_interruption_notice() {
    let seen = SeenResults::default();
    let (_host, engine, fake, sessions, _fiber) = engine_with_tools(
        FakeToolRuntime::new(),
        tool_then_answer(vec![("a", "solo")], seen),
    )
    .await;
    let (handle, running) = start(engine);

    wait_started(&fake, 1).await;
    handle.abort();
    let report = tokio::time::timeout(WAIT, running.report())
        .await
        .expect("the loop waited for the running call after the abort");

    assert_eq!(report.outcome, LoopOutcome::Interrupted);
    assert!(
        !report.turns[0].succeeded,
        "an interrupted turn did not succeed"
    );
    let outline: Vec<String> = sessions.appended().iter().map(outline).collect();
    assert_eq!(
        outline,
        [
            "User:text",
            "Assistant:use:a",
            "Tool:result:a:true",
            "User:text",
        ],
        "the cancelled result is written first and the notice last"
    );

    let messages = sessions.appended();
    let [
        MessageBlock::ToolResult {
            content, is_error, ..
        },
    ] = messages[2].blocks()
    else {
        panic!("the third message is the tool result of call a");
    };
    assert_eq!(is_error, &true);
    assert_eq!(
        content,
        &serde_json::json!(
            "The tool call was cancelled by the user before it completed. Any partial effects are unknown."
        )
    );

    let notice = messages.last().expect("the interruption notice is written");
    let Message::User(body) = notice else {
        panic!("the notice is a user message");
    };
    let [MessageBlock::Text { text }] = body.content.as_slice() else {
        panic!("the notice is one text block");
    };
    assert_eq!(text, "[Request interrupted by user]");
    assert!(
        body.synthesized && notice.head().is_persist && notice.head().is_mute,
        "the notice is synthesized, persisted and muted"
    );
    assert_eq!(
        notice.head().meta.get("agentInterrupted"),
        Some(&serde_json::json!("user"))
    );
}

/// SDV for `LoopEngine::tool_execution`
///
/// # Brief
/// 1. 模型返回一个独占调用；它开始执行后让会话的每次写入都等待 10 秒，再中止运行。
/// 2. 确认补写的工具结果和终止说明都在 3 秒的结算时限处放弃，各记一条错误，运行仍然以被中断结束。
#[tokio::test]
async fn sdv_settlement_writes_that_exceed_the_time_limit_are_reported() {
    let seen = SeenResults::default();
    let (_host, engine, fake, sessions, _fiber) = engine_with_tools(
        FakeToolRuntime::new(),
        tool_then_answer(vec![("a", "solo")], seen),
    )
    .await;
    let (handle, running) = start(engine);

    wait_started(&fake, 1).await;
    // 此后的每次写入都要等 10 秒，超过结算写入的 3 秒时限。
    sessions.delay_appends(std::time::Duration::from_secs(10));
    handle.abort();
    let started = std::time::Instant::now();
    let report = tokio::time::timeout(WAIT, running.report())
        .await
        .expect("the loop did not give up on the settlement writes");

    assert!(
        started.elapsed() < std::time::Duration::from_secs(4),
        "the settlement writes are bounded by one time limit: {:?}",
        started.elapsed()
    );

    assert_eq!(report.outcome, LoopOutcome::Interrupted);
    assert_eq!(
        report.errors.len(),
        2,
        "one error per settlement write that was given up"
    );
    assert_eq!(report.errors[0].phase, ErrorPhase::ToolExecution);
    assert_eq!(report.errors[0].reason, LoopErrorReason::HandlerFailed);
    assert!(
        report.errors[0]
            .message
            .contains("tool result a was not written")
    );
    assert!(report.errors[0].message.contains("time limit"));
    assert_eq!(report.errors[1].phase, ErrorPhase::Finalize);
    assert_eq!(report.errors[1].reason, LoopErrorReason::HandlerFailed);
    assert!(report.errors[1].message.contains("interruption notice"));
    assert!(report.errors[1].message.contains("time limit"));
    let outline: Vec<String> = sessions.appended().iter().map(outline).collect();
    assert_eq!(
        outline,
        ["User:text", "Assistant:use:a"],
        "neither the tool result nor the notice was written"
    );
}

/// SDV for `LoopEngine::tool_execution`
///
/// # Brief
/// 1. 模型返回三个可并行的调用；它们开始执行后让会话的每次写入都等待 10 秒，再中止运行。
/// 2. 确认三个工具结果在同一个结算时限处各自放弃、各记一条错误，终止说明再记一条；
///    循环只等了一次时限，运行仍然以被中断结束。
#[tokio::test]
async fn sdv_every_settlement_write_that_runs_out_of_time_is_reported() {
    let seen = SeenResults::default();
    let (_host, engine, fake, sessions, _fiber) = engine_with_tools(
        FakeToolRuntime::new(),
        tool_then_answer(vec![("a", "fast"), ("b", "fast"), ("c", "fast")], seen),
    )
    .await;
    let (handle, running) = start(engine);

    wait_started(&fake, 3).await;
    // 此后的每次写入都要等 10 秒，超过结算写入的 3 秒时限。
    sessions.delay_appends(std::time::Duration::from_secs(10));
    handle.abort();
    let started = std::time::Instant::now();
    let report = tokio::time::timeout(WAIT, running.report())
        .await
        .expect("the loop did not give up on the settlement writes");

    assert!(
        started.elapsed() < std::time::Duration::from_secs(4),
        "the settlement writes are bounded by one time limit: {:?}",
        started.elapsed()
    );

    assert_eq!(report.outcome, LoopOutcome::Interrupted);
    let errors: Vec<(&ErrorPhase, &str)> = report
        .errors
        .iter()
        .map(|error| (&error.phase, error.message.as_str()))
        .collect();
    let tool_errors: Vec<&str> = errors
        .iter()
        .filter(|(phase, _)| **phase == ErrorPhase::ToolExecution)
        .map(|(_, message)| *message)
        .collect();
    assert_eq!(
        tool_errors.len(),
        3,
        "one error per tool result that was given up: {errors:?}"
    );
    for (message, id) in tool_errors.iter().zip(["a", "b", "c"]) {
        assert!(
            message.contains(&format!("tool result {id} was not written"))
                && message.contains("time limit"),
            "the error names the call and the time limit: {message}"
        );
    }
    let notice_errors: Vec<&str> = errors
        .iter()
        .filter(|(phase, _)| **phase == ErrorPhase::Finalize)
        .map(|(_, message)| *message)
        .collect();
    assert_eq!(notice_errors.len(), 1, "{errors:?}");
    assert!(
        notice_errors[0].contains("interruption notice") && notice_errors[0].contains("time limit"),
        "the notice error names the notice and the time limit: {}",
        notice_errors[0]
    );
    assert_eq!(report.errors.len(), 4, "{errors:?}");
    for error in &report.errors {
        assert_eq!(error.reason, LoopErrorReason::HandlerFailed);
    }
    let outline: Vec<String> = sessions.appended().iter().map(outline).collect();
    assert_eq!(
        outline,
        [
            "User:text",
            "Assistant:use:a",
            "Assistant:use:b",
            "Assistant:use:c"
        ],
        "no tool result and no notice was written"
    );
}

/// SDV for `LoopEngine::tool_execution`
///
/// # Brief
/// 1. 模型返回一个工具调用。
/// 2. 确认工具运行时收到的调用背景带有会话、轮次、代理实例和发起调用的消息。
#[tokio::test]
async fn prepare_passes_origin_to_call_context() {
    let seen = SeenResults::default();
    let fake = FakeToolRuntime::new();
    let (_host, engine, fake, sessions, _fiber) =
        engine_with_tools(fake, tool_then_answer(vec![("a", "fast")], seen)).await;
    let (_handle, running) = start(engine);
    wait_started(&fake, 1).await;
    fake.release("a");
    let report = running.report().await;
    assert_eq!(report.outcome, LoopOutcome::Completed);

    let origin = fake.origin("a").expect("the call was prepared");
    assert_eq!(origin.session_id.as_deref(), Some("s"));
    assert!(
        origin
            .turn_id
            .as_deref()
            .is_some_and(|turn| !turn.is_empty())
    );
    assert_eq!(origin.agent_instance_id.as_deref(), Some("a"));
    let appended = sessions.appended();
    let assistant = appended
        .iter()
        .find(|message| {
            matches!(message, Message::Assistant(_))
                && message.blocks().iter().any(
                    |block| matches!(block, MessageBlock::ToolUse { id, .. } if id.as_str() == "a"),
                )
        })
        .expect("the assistant message carrying the call");
    assert_eq!(
        origin.tool_message_id.as_deref(),
        Some(assistant.head().id.0.as_str()),
        "the origin names the assistant message that carries the call"
    );
}

/// 通过真正的 Runtime worker 驱动两轮，在模型流及并行工具的 future 内核对 Turn。
#[tokio::test]
async fn model_stream_and_parallel_tools_share_only_their_turn() {
    use agent_observation::{current_context, for_run, run_root};

    let (tx, mut turns) = tokio::sync::mpsc::unbounded_channel();
    let first = AtomicBool::new(true);
    let model = TestModel(move |_| {
        let turn = current_context().expect("model preparation inside turn");
        tx.send(turn.clone()).unwrap();
        let chunks = if first.swap(false, Ordering::SeqCst) {
            call_chunks(&[call_block("a", "fast"), call_block("b", "fast")])
        } else {
            answer_chunks()
        };
        Ok(prepared(move |_| {
            futures_util::stream::iter(chunks)
                .then(move |chunk| {
                    let turn = turn.clone();
                    async move {
                        tokio::task::yield_now().await;
                        assert_eq!(current_context().unwrap().span_id(), turn.span_id());
                        chunk
                    }
                })
                .boxed()
        }))
    });
    let (_host, runtime, fake, _sessions) = runtime_with_tools(model).await;
    let submission = submit(&runtime).await;
    wait_started(&fake, 2).await;
    let first = turns.try_recv().unwrap();
    assert!(current_context().is_none());
    fake.release("b");
    fake.release("a");
    let report = run_report(&runtime, submission).await;
    assert_eq!(report.outcome, LoopOutcome::Completed);
    let second = turns.try_recv().unwrap();
    let run = report.run_id.as_str();
    let root = run_root("s", run).unwrap();
    for (index, turn) in [(1, &first), (2, &second)] {
        assert_eq!(turn.trace_id(), root.trace_id());
        assert_eq!(turn.parent_span_id(), Some(root.span_id()));
        assert_eq!(turn.operation_id(), Some(run));
        assert_eq!(turn.turn_id().unwrap(), format!("{run}/{index}"));
    }
    assert_ne!(first.span_id(), second.span_id());
    assert_eq!(for_run("s", run).unwrap().span_id(), second.span_id());
    assert_eq!(fake.ended_ids().len(), 2);
    assert!(
        fake.observed_spans()
            .iter()
            .all(|span| span.as_deref() == Some(first.span_id()))
    );
}
