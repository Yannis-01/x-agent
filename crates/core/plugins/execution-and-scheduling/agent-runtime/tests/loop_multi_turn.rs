//! 验证模型流中的工具请求如何结算并回传。

#[path = "support/loop_services.rs"]
mod loop_services;

use agent_runtime_contracts::execution_and_scheduling::*;
use agent_runtime_contracts::services::execution_and_scheduling::{LoopFactory, LoopHandle};
use codeagent_plugin_agent_runtime::v2::loop_runtime::*;
use context_management_contracts::context::service::ContextService;
use cordis_plugin_sdk::{InjectSpec, Runtime};
use core_contracts::ErrorCategory;
use futures_util::{StreamExt, stream};
use loop_services::{
    TestContext, TestModel, final_answer, loop_context, model_context, prepared, publish_context,
    publish_model, reply, tool_block,
};
use model_access_contracts::inference::{Chunk, ContentBlock, MessageContent};
use model_access_contracts::services::LlmRuntimeService;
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
async fn final_reply_without_tools_ends_the_run_after_one_request() {
    let model = TestModel(|_| Ok(prepared(|_| stream::iter([final_answer()]).boxed())));
    let (_runtime, plugin_ctx) = model_context(model).await;
    let observer = Arc::new(ObserveTools::default());
    let handle = LoopEngine::new()
        .with_plugin_ctx(plugin_ctx)
        .with_extension(observer.clone())
        .with_limits(LoopLimits {
            max_turns: Some(2),
            ..Default::default()
        })
        .create(input())
        .unwrap();

    let report = handle.run().await;
    assert_eq!(report.outcome, LoopOutcome::Completed);
    assert_eq!(report.reply.as_deref(), Some("done"));
    assert_eq!(report.turns.len(), 1);
    assert!(report.turns[0].finalize_complete);
    assert_eq!(report.usage.model_requests, 1);
    assert_eq!(report.usage.tool_calls, 0);
    assert!(observer.0.lock().unwrap().is_empty());
    assert_eq!(handle.abort(), AbortResult::AlreadyCompleted);
}

#[tokio::test]
async fn git_bash_runs_and_returns_output_in_the_next_model_request() {
    let model = TestModel(|_| {
        Ok(prepared(|call| {
            assert!(call.tools.iter().any(|tool| {
                tool.name == "git-bash"
                    && tool.input_schema["required"] == serde_json::json!(["command"])
            }));
            for message in &call.messages {
                if let MessageContent::Blocks(blocks) = &message.content {
                    for block in blocks {
                        if let ContentBlock::ToolResult {
                            tool_use_id,
                            content,
                            is_error,
                            ..
                        } = block
                        {
                            assert_eq!(tool_use_id, "git-bash-test");
                            assert_eq!(
                                content.as_ref().and_then(|content| match content {
                                    MessageContent::Text(text) => Some(text.as_str()),
                                    _ => None,
                                }),
                                Some("loop-bash-ok")
                            );
                            assert_eq!(*is_error, Some(false));
                            return stream::iter([final_answer()]).boxed();
                        }
                    }
                }
            }
            let block = ContentBlock::ToolUse {
                id: "git-bash-test".into(),
                name: "git-bash".into(),
                input: serde_json::json!({"command": "printf '%s' loop-bash-ok"}),
                caller: None,
                cache_control: None,
            };
            stream::iter([
                Chunk::BlockCompleted {
                    block_index: 0,
                    block: block.clone(),
                },
                reply(vec![block], 1),
            ])
            .boxed()
        }))
    });
    let (_runtime, plugin_ctx) = model_context(model).await;
    let report = LoopEngine::new()
        .with_plugin_ctx(plugin_ctx)
        .with_limits(LoopLimits {
            max_turns: Some(2),
            ..Default::default()
        })
        .create(input())
        .unwrap()
        .run()
        .await;
    assert_eq!(report.outcome, LoopOutcome::Completed);
    assert_eq!(report.reply.as_deref(), Some("done"));
    assert_eq!(report.usage.tool_calls, 1);
}

#[tokio::test]
async fn unsupported_tool_is_rejected_and_returned_to_the_model() {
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
            stream::iter([completed_tool(), final_answer()]).boxed()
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
    // 模型每次都要求调用工具，所以用轮数上限让运行在第 2 轮之后停下。
    let handle = LoopEngine::new()
        .with_plugin_ctx(plugin_ctx)
        .with_extension(observer.clone())
        .with_limits(LoopLimits {
            max_turns: Some(2),
            ..Default::default()
        })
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
    assert_eq!(report.outcome, LoopOutcome::Stopped);
    assert_eq!(report.stop_reason, Some(StopReason::MaxTurns));
    assert_eq!(report.turns.len(), 2);
    assert_eq!(report.usage.model_requests, 2);
    assert_eq!(report.usage.tool_calls, 2);
    assert!(report.turns.iter().all(|turn| turn.finalize_complete));
    // 引擎因为工具调用进入下一轮，不询问扩展，所以没有续推记录。
    assert!(report.continuation_history.is_empty());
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
        ContentBlock::ToolUse { id, .. } if id == "a"
    )));
    assert!(requests[1].iter().any(|block| matches!(
        block,
        ContentBlock::ToolResult {
            tool_use_id,
            content: Some(MessageContent::Text(text)),
            is_error: Some(true),
            ..
        } if tool_use_id == "a" && text.contains("unsupported tool")
    )));
}

#[tokio::test]
async fn tool_policy_removes_git_bash_from_the_offered_tools() {
    let model = TestModel(|_| {
        Ok(prepared(|call| {
            // The policy denies git-bash, so the model must not see it in the tool list.
            assert!(call.tools.iter().all(|tool| tool.name != "git-bash"));
            stream::iter([final_answer()]).boxed()
        }))
    });
    let (_runtime, plugin_ctx) = model_context(model).await;
    let mut agent_context =
        agent_runtime_contracts::execution_and_scheduling::AgentContext::default();
    agent_context.tool_policy = Some(ToolPolicy {
        allow: None,
        deny: vec!["git-bash".into()],
    });
    let report = LoopEngine::new()
        .with_plugin_ctx(plugin_ctx)
        .create(LoopInput {
            agent_context: Arc::new(agent_context),
            ..input()
        })
        .unwrap()
        .run()
        .await;
    assert_eq!(report.outcome, LoopOutcome::Completed);
    assert_eq!(report.reply.as_deref(), Some("done"));
}

/// 上下文提供的工具清单按实例策略过滤：deny 的工具不下发，其余保留并补上内置 git-bash。
#[tokio::test]
async fn tool_policy_filters_the_tools_provided_by_the_context() {
    let model = TestModel(|_| {
        Ok(prepared(|call| {
            let names: Vec<&str> = call.tools.iter().map(|tool| tool.name.as_str()).collect();
            assert!(names.contains(&"Read"));
            assert!(!names.contains(&"Glob"));
            assert!(names.contains(&"git-bash"));
            stream::iter([final_answer()]).boxed()
        }))
    });
    let mut context = TestContext::default();
    context.tools = vec![
        model_access_contracts::inference::ToolSchema {
            name: "Read".into(),
            description: None,
            input_schema: serde_json::json!({"type": "object"}),
            cache_control: None,
            allowed_callers: None,
            defer_loading: None,
            eager_input_streaming: None,
            strict: None,
        },
        model_access_contracts::inference::ToolSchema {
            name: "Glob".into(),
            description: None,
            input_schema: serde_json::json!({"type": "object"}),
            cache_control: None,
            allowed_callers: None,
            defer_loading: None,
            eager_input_streaming: None,
            strict: None,
        },
    ];
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    publish_context(&runtime, context).await;
    publish_model(&runtime, model).await;
    let (plugin_ctx, _fiber) = loop_context(
        &runtime,
        InjectSpec::none()
            .require::<ContextService>()
            .require::<LlmRuntimeService>(),
    )
    .await;
    let mut agent_context =
        agent_runtime_contracts::execution_and_scheduling::AgentContext::default();
    agent_context.tool_policy = Some(ToolPolicy {
        allow: None,
        deny: vec!["Glob".into()],
    });
    let report = LoopEngine::new()
        .with_plugin_ctx(plugin_ctx)
        .create(LoopInput {
            agent_context: Arc::new(agent_context),
            ..input()
        })
        .unwrap()
        .run()
        .await;
    assert_eq!(report.outcome, LoopOutcome::Completed);
}

/// 工具请求不可执行时仍然正常结算工具阶段。
#[tokio::test]
async fn rejected_tool_requests_are_recorded_for_the_turn() {
    let model = TestModel(|_| {
        Ok(prepared(|_| {
            stream::iter([completed_tool(), reply(vec![tool_block("a", "first")], 1)]).boxed()
        }))
    });
    let (_runtime, plugin_ctx) = model_context(model).await;
    let handle = LoopEngine::new()
        .with_plugin_ctx(plugin_ctx)
        .with_limits(LoopLimits {
            max_turns: Some(1),
            ..Default::default()
        })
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
