//! 验证模型流中的工具请求在工具阶段占位期间如何结算。

#[path = "support/loop_services.rs"]
mod loop_services;

use agent_runtime_contracts::execution_and_scheduling::*;
use agent_runtime_contracts::services::execution_and_scheduling::{LoopFactory, LoopHandle};
use codeagent_plugin_agent_runtime::plugin::LlmRuntimeService;
use codeagent_plugin_agent_runtime::v2::loop_runtime::*;
use context_management_contracts::context::service::ContextService;
use cordis_plugin_sdk::{InjectSpec, Listener, Runtime};
use core_contracts::ErrorCategory;
use futures_util::{StreamExt, stream};
use loop_services::{
    TestContext, TestModel, loop_context, model_context, prepared, publish_context, publish_model,
    reply, tool_block,
};
use model_access_contracts::inference::{Chunk, ContentBlock, MessageContent};
use std::sync::{Arc, Mutex};

fn input() -> LoopInput {
    LoopInput {
        runtime_id: "rt".into(),
        session_id: "s".into(),
        agent_instance_id: "a".into(),
        submission_id: "sub".into(),
        run_id: "r".into(),
        agent_context: Default::default(),
        prompt: Prompt::text("save an artifact"),
        cancellation: Default::default(),
    }
}

#[derive(Default)]
struct ObserveTools(Mutex<Vec<Vec<String>>>);

impl LoopExtension for ObserveTools {
    fn before<'a>(&'a self, phase: Phase, ctx: &'a mut LoopContext) -> HookFuture<'a, ()> {
        Box::pin(async move {
            if phase == Phase::ToolExecution {
                self.0
                    .lock()
                    .unwrap()
                    .push(ctx.payload.turn.tool_calls.clone());
            }
            Ok(())
        })
    }
}

fn completed_tool() -> Chunk {
    Chunk::BlockCompleted {
        block_index: 0,
        block: tool_block("a", "first"),
    }
}

#[tokio::test]
async fn completed_tool_reaches_the_placeholder_without_submission() {
    let requests = Arc::new(Mutex::new(Vec::new()));
    let seen = requests.clone();
    let model = TestModel(move |_| {
        let seen = seen.clone();
        Ok(prepared(move |call| {
            assert_eq!(call.system[0].text, "system from context");
            // 记录每次请求里带内容块的消息；第 1 轮只有对话内容，之后带工具调用和结果。
            let blocks = call
                .messages
                .iter()
                .filter_map(|message| match &message.content {
                    MessageContent::Blocks(blocks) => Some(blocks.as_slice()),
                    MessageContent::Text(_) => None,
                })
                .flatten()
                .cloned()
                .collect::<Vec<_>>();
            seen.lock().unwrap().push(blocks);
            stream::iter([completed_tool(), reply(vec![tool_block("a", "first")], 1)]).boxed()
        }))
    });
    let context = TestContext::default();
    let observer = Arc::new(ObserveTools::default());
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    publish_context(&runtime, context.clone()).await;
    publish_model(&runtime, model).await;
    let (plugin_ctx, _fiber) = loop_context(
        &runtime,
        InjectSpec::none()
            .require::<ContextService>()
            .require::<LlmRuntimeService>(),
    )
    .await;
    plugin_ctx
        .on::<LoopContinuationWaterfall>(Listener::around(
            |_, input: LoopContinuationInput, next| {
                Box::pin(async move {
                    if input.turn_count == 1 && input.tool_call_count > 0 {
                        Ok(Continuation {
                            is_continue: true,
                            ..Default::default()
                        })
                    } else {
                        next.run(input).await
                    }
                })
            },
        ))
        .unwrap();
    let handle = LoopEngine::new()
        .with_plugin_ctx(plugin_ctx)
        .with_extension(observer.clone())
        .create(input())
        .unwrap();
    let report = handle.run().await;
    let name = match tool_block("a", "first") {
        ContentBlock::ToolUse { name, .. } => name,
        _ => unreachable!(),
    };
    assert_eq!(
        *observer.0.lock().unwrap(),
        [vec![name.clone()], vec![name]]
    );
    assert_eq!(
        context.events(),
        ["get", "create", "snapshot", "get", "snapshot"]
    );
    assert_eq!(report.outcome, LoopOutcome::Completed);
    assert_eq!(report.usage.model_requests, 2);
    assert_eq!(report.usage.tool_calls, 2);
    assert!(report.turns.iter().all(|turn| turn.finalize_complete));
    // 第 1 轮的请求里没有工具交换；第 2 轮的请求带上了第 1 轮的工具调用及其结果。
    let requests = requests.lock().unwrap();
    assert!(requests[0].iter().all(|block| {
        !matches!(
            block,
            ContentBlock::ToolUse { .. } | ContentBlock::ToolResult { .. }
        )
    }));
    assert!(requests[1].iter().any(|block| matches!(
        block,
        ContentBlock::ToolResult {
            tool_use_id,
            content: Some(MessageContent::Text(text)),
            ..
        } if tool_use_id == "a" && text == "tool call return"
    )));
}

/// 临时默认实现为每个工具调用生成结果，本轮数据保留工具调用与结果。
#[tokio::test]
async fn placeholder_tool_results_are_recorded_for_the_turn() {
    let model = TestModel(|_| {
        Ok(prepared(|_| {
            stream::iter([completed_tool(), reply(vec![tool_block("a", "first")], 1)]).boxed()
        }))
    });
    let (_runtime, plugin_ctx) = model_context(model).await;
    let handle = LoopEngine::new()
        .with_plugin_ctx(plugin_ctx)
        .create(input())
        .unwrap();
    let report = handle.run().await;
    assert_eq!(report.turns.len(), 1);
    assert_eq!(report.usage.tool_calls, 1);
    assert_eq!(report.turns[0].tools_submitted, 1);
    assert_eq!(
        report.turns[0]
            .phases
            .iter()
            .find(|phase| phase.phase == Phase::ToolExecution)
            .map(|phase| phase.result),
        Some(PhaseResult::Completed)
    );
}

#[tokio::test]
async fn model_stream_failure_skips_the_tool_phase_and_finalizes() {
    let model = TestModel(|_| {
        Ok(prepared(|_| {
            stream::iter([
                completed_tool(),
                Chunk::Finish(Err(ErrorCategory::Internal.into())),
            ])
            .boxed()
        }))
    });
    let (_runtime, plugin_ctx) = model_context(model).await;
    let handle = LoopEngine::new()
        .with_plugin_ctx(plugin_ctx)
        .create(input())
        .unwrap();
    let report = handle.run().await;
    assert_eq!(report.outcome, LoopOutcome::Failed);
    assert!(report.turns[0].finalize_complete);
    assert_eq!(report.usage.tool_calls, 0);
    assert!(report.turns[0].phases.iter().any(|phase| {
        phase.phase == Phase::ToolExecution && phase.result == PhaseResult::NotExecuted
    }));
}
