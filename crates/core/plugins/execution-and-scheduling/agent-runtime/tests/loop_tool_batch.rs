//! 工具批次调度的集成测试：执行方式判定、结果归集顺序、取消结算和计数。

#[path = "support/loop_services.rs"]
mod loop_services;
#[path = "support/tool_services.rs"]
mod tool_services;

use agent_runtime_contracts::execution_and_scheduling::*;
use agent_runtime_contracts::services::execution_and_scheduling::AgentRuntimeService;
use codeagent_plugin_agent_runtime::AgentRuntimePlugin;
use cordis_plugin_sdk::{Runtime, ServiceLease};
use futures_util::StreamExt;
use loop_services::{TestContext, TestModel, prepared, publish_context, publish_model, reply};
use model_access_contracts::inference::{Chunk, ContentBlock, LlmRuntimeApi, MessageContent};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};
use tool_services::FakeToolRuntime;

/// 等待工具运行时的最长时间；超过它说明被测行为没有发生，测试失败而不是挂住。
const WAIT: std::time::Duration = std::time::Duration::from_secs(5);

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
                ContentBlock::ToolResult { content, .. } => match content {
                    Some(MessageContent::Text(text)) => Some(text.clone()),
                    _ => None,
                },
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
fn blocks_then_answer(blocks: Vec<ContentBlock>, seen: SeenResults) -> impl LlmRuntimeApi + 'static {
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

/// 发布模型服务和工具运行时替身，激活带工具权限的 Runtime，返回宿主和运行时服务。
///
/// 返回的宿主必须由调用方持有到测试结束，否则服务会提前关闭。
async fn runtime_with_tools(
    model: impl LlmRuntimeApi + 'static,
) -> (Runtime, ServiceLease<AgentRuntimeService>, FakeToolRuntime) {
    let host = Runtime::new(tokio::runtime::Handle::current());
    publish_context(&host, TestContext::default()).await;
    publish_model(&host, model).await;
    let fake = FakeToolRuntime::new();
    tool_services::publish_tools(&host, &fake).await;
    let context = host.context();
    context
        .plugin(AgentRuntimePlugin, Some(Arc::new(tool_execution_contracts::ToolAuthority::new())))
        .await
        .unwrap();
    let runtime = context.lease::<AgentRuntimeService>().unwrap();
    (host, runtime, fake)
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
    let (_host, runtime, fake) =
        runtime_with_tools(tool_then_answer(vec![("a", "fast"), ("b", "fast")], seen.clone())).await;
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
    let (_host, runtime, fake) = runtime_with_tools(tool_then_answer(
        vec![("a", "fast"), ("b", "solo"), ("c", "fast")],
        seen.clone(),
    ))
    .await;
    let submission = submit(&runtime).await;

    wait_started(&fake, 1).await;
    assert_eq!(fake.started_ids(), ["a"], "only the first call starts before it returns");

    fake.release("a");
    wait_started(&fake, 2).await;
    assert_eq!(fake.started_ids(), ["a", "b"]);
    assert_eq!(fake.ended_ids(), ["a"], "the second call starts after the first has ended");

    fake.release("b");
    wait_started(&fake, 3).await;
    assert_eq!(fake.started_ids(), ["a", "b", "c"]);
    assert_eq!(fake.ended_ids(), ["a", "b"], "the third call starts after the second has ended");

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
    let (_host, runtime, fake) = runtime_with_tools(tool_then_answer(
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
    let (_host, runtime, fake) = runtime_with_tools(blocks_then_answer(calls, seen.clone())).await;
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
