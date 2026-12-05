//! 验证 Loop 把运行中产生的对话写回会话：用户输入、模型回复和工具结果。

#[path = "support/loop_services.rs"]
mod loop_services;

use agent_runtime_contracts::execution_and_scheduling::*;
use agent_runtime_contracts::services::execution_and_scheduling::{LoopFactory, LoopHandle};
use codeagent_plugin_agent_runtime::v2::loop_runtime::*;
use context_management_contracts::context::service::ContextService;
use context_management_contracts::session::service::SessionService;
use context_management_contracts::session::{Message, MessageBlock, MessageRole};
use cordis_plugin_sdk::{InjectSpec, PluginRunContext, Runtime};
use futures_util::StreamExt;
use loop_services::{
    RecordingSessions, TestContext, TestModel, loop_context, prepared, publish_context,
    publish_model, publish_sessions, reply, tool_block,
};
use model_access_contracts::inference::{
    AdapterMessage, Chunk, ContentBlock, LlmRuntimeApi, MessageContent, Role,
};
use model_access_contracts::services::LlmRuntimeService;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};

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

/// 每条消息一行简写：角色加上各内容块的种类，便于核对写入顺序。
fn outline(message: &Message) -> String {
    let blocks = message
        .content
        .iter()
        .map(|block| match block {
            MessageBlock::Text(_) => "text".to_owned(),
            MessageBlock::ToolUse { id, .. } => format!("use:{}", id.0),
            MessageBlock::ToolResult {
                tool_use_id, is_error, ..
            } => format!("result:{}:{is_error}", tool_use_id.0),
            other => format!("{other:?}"),
        })
        .collect::<Vec<_>>()
        .join(",");
    format!("{:?}:{}", message.role, blocks)
}

/// 挂载会话服务替身和模型服务，返回 Loop 使用的宿主上下文和会话替身。
async fn loop_with_sessions(
    model: impl LlmRuntimeApi + 'static,
) -> (PluginRunContext, RecordingSessions) {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let sessions = publish_sessions(&runtime).await;
    publish_model(&runtime, model).await;
    let (plugin_ctx, _fiber) = loop_context(
        &runtime,
        InjectSpec::none()
            .require::<LlmRuntimeService>()
            .optional::<SessionService>(),
    )
    .await;
    (plugin_ctx, sessions)
}

/// 第 1 次请求返回一个工具调用，之后给出最终答复。
fn tool_then_answer() -> impl LlmRuntimeApi + 'static {
    let first = Arc::new(AtomicBool::new(true));
    TestModel(move |_| {
        let first = first.clone();
        Ok(prepared(move |_| {
            let chunks = if first.swap(false, Ordering::SeqCst) {
                tool_call_chunks()
            } else {
                text_chunks()
            };
            futures_util::stream::iter(chunks).boxed()
        }))
    })
}

/// 模型流：先完成一个工具调用块，再以包含同一个工具调用的回复结束。
fn tool_call_chunks() -> Vec<Chunk> {
    vec![
        Chunk::BlockCompleted {
            block_index: 0,
            block: tool_block("a", "first"),
        },
        reply(vec![tool_block("a", "first")], 1),
    ]
}

/// 纯文本回复的模型流：先完成正文块，再以包含同一段正文的回复结束。
/// 真实的模型服务对每个完成的块都会发出完成事件，这里保持相同的形状。
fn text_chunks() -> Vec<Chunk> {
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

/// 工具结果紧跟在对应的工具调用之后写入会话，每个结果一条工具消息。
#[tokio::test]
async fn tool_results_are_written_to_the_session_after_their_tool_calls() {
    let (plugin_ctx, sessions) = loop_with_sessions(tool_then_answer()).await;

    let report = LoopEngine::new()
        .with_plugin_ctx(plugin_ctx)
        .create(input())
        .unwrap()
        .run()
        .await;

    // 这里没有 Tool Runtime，工具调用被拒绝；被拒绝的结果同样要写入会话。
    assert_eq!(report.outcome, LoopOutcome::Completed);
    let outline: Vec<String> = sessions.appended().iter().map(outline).collect();
    assert_eq!(
        outline,
        [
            "User:text",
            "Assistant:use:a",
            "Tool:result:a:true",
            "Assistant:text",
        ]
    );
}

/// 会话服务拒绝写入工具结果时，本轮记为工具阶段出错，运行失败。
#[tokio::test]
async fn a_failed_tool_result_append_fails_the_turn_in_the_tool_phase() {
    let (plugin_ctx, sessions) = loop_with_sessions(tool_then_answer()).await;
    // 用户输入和模型回复块先写入，之后再拒绝：被拒绝的只会是工具结果。
    sessions.refuse_appends_after(2);

    let report = LoopEngine::new()
        .with_plugin_ctx(plugin_ctx)
        .create(input())
        .unwrap()
        .run()
        .await;

    assert_eq!(report.outcome, LoopOutcome::Failed);
    let turn = &report.turns[0];
    assert_eq!(turn.errors.len(), 1);
    assert_eq!(turn.errors[0].phase, ErrorPhase::ToolExecution);
    assert_eq!(turn.errors[0].reason, LoopErrorReason::HandlerFailed);
    assert_eq!(sessions.appended().len(), 2);
}

/// 没有会话服务时工具结果不写入，运行照常完成。
#[tokio::test]
async fn without_a_session_service_tool_results_are_not_written() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    publish_model(&runtime, tool_then_answer()).await;
    let (plugin_ctx, _fiber) =
        loop_context(&runtime, InjectSpec::none().require::<LlmRuntimeService>()).await;

    let report = LoopEngine::new()
        .with_plugin_ctx(plugin_ctx)
        .create(input())
        .unwrap()
        .run()
        .await;

    assert_eq!(report.outcome, LoopOutcome::Completed);
    assert_eq!(report.usage.tool_calls, 1);
}

/// 第 2 次请求从会话读到第一轮的工具调用和结果，而不是只剩工具调用。
#[tokio::test]
async fn the_next_request_sees_the_tool_result_of_the_previous_turn() {
    let requests = Arc::new(Mutex::new(Vec::new()));
    let seen = requests.clone();
    let first = Arc::new(AtomicBool::new(true));
    let model = TestModel(move |_| {
        let seen = seen.clone();
        let first = first.clone();
        Ok(prepared(move |call| {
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
            let chunks = if first.swap(false, Ordering::SeqCst) {
                tool_call_chunks()
            } else {
                text_chunks()
            };
            futures_util::stream::iter(chunks).boxed()
        }))
    });
    let (plugin_ctx, _sessions) = loop_with_sessions(model).await;

    let report = LoopEngine::new()
        .with_plugin_ctx(plugin_ctx)
        .create(input())
        .unwrap()
        .run()
        .await;

    assert_eq!(report.outcome, LoopOutcome::Completed);
    let requests = requests.lock().unwrap();
    assert!(requests[0].iter().all(|block| {
        !matches!(
            block,
            ContentBlock::ToolUse { .. } | ContentBlock::ToolResult { .. }
        )
    }));
    let second = &requests[1];
    assert!(
        second
            .iter()
            .any(|block| matches!(block, ContentBlock::ToolUse { id, .. } if id == "a"))
    );
    assert!(
        second
            .iter()
            .any(|block| matches!(block, ContentBlock::ToolResult { tool_use_id, .. } if tool_use_id == "a"))
    );
}

/// 模型流失败时没有工具结果可写，会话里不会出现工具消息。
#[tokio::test]
async fn no_tool_result_is_written_when_the_model_stream_fails() {
    let model = TestModel(|_| {
        Ok(prepared(|_| {
            futures_util::stream::iter([
                Chunk::BlockCompleted {
                    block_index: 0,
                    block: tool_block("a", "first"),
                },
                Chunk::Finish(Err(core_contracts::ErrorCategory::Internal.into())),
            ])
            .boxed()
        }))
    });
    let (plugin_ctx, sessions) = loop_with_sessions(model).await;

    let report = LoopEngine::new()
        .with_plugin_ctx(plugin_ctx)
        .create(input())
        .unwrap()
        .run()
        .await;

    assert_eq!(report.outcome, LoopOutcome::Failed);
    assert_eq!(report.usage.tool_calls, 0);
    assert!(
        sessions
            .appended()
            .iter()
            .all(|message| message.role != MessageRole::Tool),
        "模型请求失败时没有工具结果可写"
    );
}

/// 上下文服务给出的历史：一次带工具调用的模型回复，以及可选的工具结果。
fn history_with_tool_exchange(with_result: bool) -> Vec<AdapterMessage> {
    let mut messages = vec![AdapterMessage {
        role: Role::Assistant,
        content: MessageContent::Blocks(vec![tool_block("old", "earlier")]),
    }];
    if with_result {
        messages.push(AdapterMessage {
            role: Role::User,
            content: MessageContent::Blocks(vec![ContentBlock::ToolResult {
                tool_use_id: "old".into(),
                content: Some(MessageContent::Text("earlier output".into())),
                is_error: Some(false),
                cache_control: None,
            }]),
        });
    }
    messages
}

/// 上一次运行的工具调用和结果都写入会话后，下一次运行装配上下文时两者都保留。
#[tokio::test]
async fn a_completed_tool_exchange_survives_context_assembly() {
    let requests = Arc::new(Mutex::new(Vec::new()));
    let seen = requests.clone();
    let model = TestModel(move |_| {
        let seen = seen.clone();
        Ok(prepared(move |call| {
            seen.lock()
                .unwrap()
                .push(outline_blocks(&call.messages));
            futures_util::stream::iter(text_chunks()).boxed()
        }))
    });
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let mut context = TestContext::default();
    context.history = history_with_tool_exchange(true);
    publish_context(&runtime, context).await;
    publish_model(&runtime, model).await;
    let (plugin_ctx, _fiber) = loop_context(
        &runtime,
        InjectSpec::none()
            .require::<ContextService>()
            .require::<LlmRuntimeService>(),
    )
    .await;

    let report = LoopEngine::new()
        .with_plugin_ctx(plugin_ctx)
        .create(input())
        .unwrap()
        .run()
        .await;

    assert_eq!(report.outcome, LoopOutcome::Completed);
    let requests = requests.lock().unwrap();
    assert!(
        requests[0].iter().any(|block| matches!(
            block,
            ContentBlock::ToolUse { id, .. } if id == "old"
        )),
        "有结果配对的工具调用应当保留"
    );
}

/// 历史里只有工具调用、没有结果时，装配上下文会把它删掉；
/// 工具结果写入会话正是为了让这种情况不再出现。
#[tokio::test]
async fn an_unanswered_tool_call_is_dropped_from_context_assembly() {
    let requests = Arc::new(Mutex::new(Vec::new()));
    let seen = requests.clone();
    let model = TestModel(move |_| {
        let seen = seen.clone();
        Ok(prepared(move |call| {
            seen.lock()
                .unwrap()
                .push(outline_blocks(&call.messages));
            futures_util::stream::iter(text_chunks()).boxed()
        }))
    });
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let mut context = TestContext::default();
    context.history = history_with_tool_exchange(false);
    publish_context(&runtime, context).await;
    publish_model(&runtime, model).await;
    let (plugin_ctx, _fiber) = loop_context(
        &runtime,
        InjectSpec::none()
            .require::<ContextService>()
            .require::<LlmRuntimeService>(),
    )
    .await;

    let report = LoopEngine::new()
        .with_plugin_ctx(plugin_ctx)
        .create(input())
        .unwrap()
        .run()
        .await;

    assert_eq!(report.outcome, LoopOutcome::Completed);
    let requests = requests.lock().unwrap();
    assert!(
        requests[0].iter().all(|block| !matches!(
            block,
            ContentBlock::ToolUse { .. } | ContentBlock::ToolResult { .. }
        )),
        "没有结果的工具调用会被删除"
    );
}

/// 取请求里所有带内容块的消息中的各个块。
fn outline_blocks(messages: &[AdapterMessage]) -> Vec<ContentBlock> {
    messages
        .iter()
        .filter_map(|message| match &message.content {
            MessageContent::Blocks(blocks) => Some(blocks.as_slice()),
            MessageContent::Text(_) => None,
        })
        .flatten()
        .cloned()
        .collect()
}
