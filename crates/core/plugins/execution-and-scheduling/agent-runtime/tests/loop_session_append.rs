//! 验证 Loop 把运行中产生的对话写回会话：用户输入、模型回复和工具结果。

#[path = "support/loop_services.rs"]
mod loop_services;

use agent_runtime_contracts::execution_and_scheduling::*;
use agent_runtime_contracts::services::execution_and_scheduling::events::{
    LlmBlockReceivedEvent, LlmReplyCompletedEvent, LlmReplyOutcome, LoopContinuationWaterfall,
    LoopPromptArgs, LoopPromptOutput, LoopPromptWaterfall,
};
use agent_runtime_contracts::services::execution_and_scheduling::{
    LoopContinuationInput, LoopFactory, LoopHandle,
};
use codeagent_plugin_agent_runtime::v2::loop_runtime::*;
use context_management_contracts::context::service::ContextService;
use context_management_contracts::session::MessageExt;
use context_management_contracts::session::service::SessionService;
use context_management_contracts::session::{Message, MessageBlock, MessageRevision};
use cordis_plugin_sdk::{CallbackError, InjectSpec, Listener, PluginRunContext, Runtime};
use futures_util::StreamExt;
use loop_services::{
    RecordingSessions, TestContext, TestModel, final_answer_model, loop_context, prepared,
    publish_context, publish_model, publish_session_context, publish_sessions, reply, tool_block,
};
use model_access_contracts::inference::{
    AdapterCall, AdapterMessage, Chunk, ContentBlock, LlmRuntimeApi, MessageContent, Role,
};
use model_access_contracts::services::LlmRuntimeService;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};

/// 模型流在响应开始时给出的消息标识；每次回复各不相同。
const MODEL_MESSAGE_ID: &str = "3f9c1a7b-2d4e-4c8e-9a1b-0c5d6e7f8a9b";

/// 模型流的响应开始标记：带模型调用分配的消息标识，`attempt` 是这次尝试的标识。
fn start(message_id: &str, attempt: u32) -> Chunk {
    Chunk::Start(model_access_contracts::inference::BlockHeader {
        attempt_id: attempt,
        message_id: Some(message_id.into()),
        model_request_id: None,
        generation: None,
        resolved_model_id: "model".into(),
        resolved_model_name: None,
        logical_model_id: None,
        logical_model_name: None,
    })
}

/// 一次模型回复里依次完成的三个内容块：推理块和两个正文块，最后是纯文本的成功终态。
/// 响应开始标记带有模型调用分配的消息标识。
///
/// 这里不能带工具调用：测试模型对每次请求都给出同一串分片，带工具调用时每一轮之后都会续推，运行不会结束。
fn reasoning_and_text_blocks() -> Vec<Chunk> {
    let text = |body: &str| ContentBlock::Text {
        text: body.into(),
        citations: None,
        cache_control: None,
    };
    vec![
        start(MODEL_MESSAGE_ID, 1),
        Chunk::BlockCompleted {
            block_index: 0,
            block: ContentBlock::Thinking {
                thinking: "let me look".into(),
                signature: None,
            },
        },
        Chunk::BlockCompleted {
            block_index: 1,
            block: text("I will read it"),
        },
        Chunk::BlockCompleted {
            block_index: 2,
            block: text("all set"),
        },
        reply(vec![text("all set")], 1),
    ]
}

/// 每次请求都给出同一串模型流：推理和两个正文块依次完成，最后是纯文本的成功终态。
fn reasoning_and_text_model() -> impl LlmRuntimeApi + 'static {
    TestModel(|_| {
        Ok(prepared(|_| {
            futures_util::stream::iter(reasoning_and_text_blocks()).boxed()
        }))
    })
}

/// 订阅内容块事件，按发出顺序记下每个事件所属的消息 ID。
fn listen_for_message_ids(ctx: &PluginRunContext) -> Arc<Mutex<Vec<String>>> {
    let message_ids: Arc<Mutex<Vec<String>>> = Arc::default();
    let recorded = message_ids.clone();
    ctx.on(Listener::<LlmBlockReceivedEvent>::sync(move |_, event| {
        recorded
            .lock()
            .unwrap()
            .push(event.properties.block.message_id);
        Ok(())
    }))
    .unwrap();
    message_ids
}

fn input() -> LoopInput {
    LoopInput {
        is_mute: None,
        runtime_id: "rt".into(),
        session_id: "s".into(),
        agent_instance_id: "a".into(),
        submission_id: "sub".into(),
        run_id: "r".into(),
        agent_context: Default::default(),
        prompt: Prompt::text("save an artifact"),
        cancellation: Default::default(),
        origin: InputOrigin::User,
        limits: LoopLimits::default(),
    }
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

/// 每条消息一行简写：角色加上各内容块的种类，便于核对写入顺序。
fn outline(message: &Message) -> String {
    let blocks = message
        .blocks()
        .iter()
        .map(|block| match block {
            MessageBlock::Text { text: _ } => "text".to_owned(),
            MessageBlock::Thinking { thinking: _ } => "thinking".to_owned(),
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

/// 挂载会话服务替身和模型服务，返回 Loop 使用的宿主上下文和会话替身。
async fn loop_with_sessions(
    model: impl LlmRuntimeApi + 'static,
) -> (PluginRunContext, RecordingSessions) {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let sessions = publish_sessions(&runtime).await;
    publish_session_context(&runtime, &sessions).await;
    publish_model(&runtime, model).await;
    let (plugin_ctx, _fiber) = loop_context(
        &runtime,
        InjectSpec::none()
            .require::<ContextService>()
            .require::<LlmRuntimeService>()
            .require::<SessionService>(),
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

/// A concurrent append between reading and writing a tool result is retried once
/// with the fresh revision, so a completed tool call does not fail the turn.
#[tokio::test]
async fn stale_tool_result_append_retries_with_the_current_revision() {
    let (plugin_ctx, sessions) = loop_with_sessions(tool_then_answer()).await;
    // Reads are user input, assistant tool-use, then tool result. Advance the
    // revision after the third read to reproduce the reported race.
    sessions.race_read_at(3);

    let report = LoopEngine::new()
        .with_plugin_ctx(plugin_ctx)
        .create(input())
        .unwrap()
        .run()
        .await;

    assert_eq!(report.outcome, LoopOutcome::Completed);
    assert_eq!(
        sessions.expected_revisions(),
        [
            expected_revision("0"),
            expected_revision("1"),
            expected_revision("2"),
            expected_revision("3"),
            expected_revision("4"),
        ]
    );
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

/// 真实的流式分片把工具块编在正文之后：工具块索引从 2 开始，而终态回复的内容是 0 基位置。
/// 两套编号不一致时，同一个工具调用也只能写一条助手消息；否则下一轮请求会带上两个同 ID 的
/// `tool_use`，却只有一个 `tool_result`，结构化请求会被拒绝。
fn offset_tool_call_chunks() -> Vec<Chunk> {
    vec![
        Chunk::BlockCompleted {
            block_index: 2,
            block: tool_block("a", "first"),
        },
        reply(vec![tool_block("a", "first")], 1),
    ]
}

/// 第 1 次请求返回一个索引带偏移的工具调用，之后给出最终答复。
fn offset_tool_then_answer() -> impl LlmRuntimeApi + 'static {
    let first = Arc::new(AtomicBool::new(true));
    TestModel(move |_| {
        let first = first.clone();
        Ok(prepared(move |_| {
            let chunks = if first.swap(false, Ordering::SeqCst) {
                offset_tool_call_chunks()
            } else {
                text_chunks()
            };
            futures_util::stream::iter(chunks).boxed()
        }))
    })
}

/// 分片索引与终态位置编号不同时，工具调用依旧只写一条助手消息。
#[tokio::test]
async fn a_streamed_tool_block_is_written_once_whatever_its_block_index() {
    let (plugin_ctx, sessions) = loop_with_sessions(offset_tool_then_answer()).await;

    let report = LoopEngine::new()
        .with_plugin_ctx(plugin_ctx)
        .create(input())
        .unwrap()
        .run()
        .await;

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

fn expected_revision(value: &str) -> Option<MessageRevision> {
    Some(MessageRevision {
        revision_id: value.into(),
    })
}

/// SDV for checked session appends
///
/// # Brief
/// 1. 从修订 0 运行一次包含三个助手内容块的公开 Loop。
/// 2. 核对每次追加都携带刚读取的修订，运行正常完成。
#[tokio::test]
async fn sdv_session_appends_use_expected_revisions() {
    let (plugin_ctx, sessions) = loop_with_sessions(reasoning_and_text_model()).await;

    let report = LoopEngine::new()
        .with_plugin_ctx(plugin_ctx)
        .create(input())
        .unwrap()
        .run()
        .await;

    assert_eq!(report.outcome, LoopOutcome::Completed);
    assert_eq!(
        sessions.expected_revisions(),
        [
            expected_revision("0"),
            expected_revision("1"),
            expected_revision("2"),
            expected_revision("3")
        ]
    );
}

/// SDV for stale session append rejection
///
/// # Brief
/// 1. 安排会话读取返回修订 0 后，外部写入把实际修订推进为 1。
/// 2. 核对条件追加被拒绝、运行失败，且没有退化为无条件写入。
#[tokio::test]
async fn sdv_stale_revision_fails_closed() {
    let (plugin_ctx, sessions) = loop_with_sessions(reasoning_and_text_model()).await;
    sessions.race_next_read();

    let report = LoopEngine::new()
        .with_plugin_ctx(plugin_ctx)
        .create(input())
        .unwrap()
        .run()
        .await;

    assert_eq!(report.outcome, LoopOutcome::Failed);
    assert_eq!(sessions.expected_revisions(), [expected_revision("0")]);
    assert!(sessions.appended().is_empty());
    assert_eq!(report.errors.len(), 1);
    assert_eq!(report.errors[0].phase, ErrorPhase::LoopStart);
    assert_eq!(report.errors[0].reason, LoopErrorReason::HandlerFailed);
}

/// 模型回复的用量只挂在这条回复的最后一个内容块上。
///
/// 内容块边流边落盘，而 usage 要等流结束才到：前几个块先写（不带用量），最后一个块留到
/// 成功终态时带用量写；这条带用量的消息是后续上下文计量的锚点。
#[tokio::test]
async fn model_reply_usage_is_written_on_the_last_block_only() {
    let (plugin_ctx, sessions) = loop_with_sessions(reasoning_and_text_model()).await;

    let report = LoopEngine::new()
        .with_plugin_ctx(plugin_ctx)
        .create(input())
        .unwrap()
        .run()
        .await;

    assert_eq!(report.outcome, LoopOutcome::Completed);
    let appended = sessions.appended();
    let carrying: Vec<usize> = appended
        .iter()
        .enumerate()
        .filter(|(_, message)| {
            message
                .conversation()
                .is_some_and(|body| body.usage.is_some())
        })
        .map(|(index, _)| index)
        .collect();
    assert_eq!(
        carrying,
        [appended.len() - 1],
        "只有本次回复的最后一个块带用量"
    );

    let last = appended.last().expect("至少写入了一条消息");
    assert!(matches!(last, Message::Assistant(_)), "用量跟着模型回复走");
    assert_eq!(
        last.head().id.0,
        MODEL_MESSAGE_ID,
        "用量跟着这次回复的消息标识"
    );
    let usage = last
        .conversation()
        .and_then(|body| body.usage)
        .expect("最后一个块带着用量");
    assert_eq!(usage.input_tokens, 1, "用量取自成功终态里的输入 token");
    assert_eq!(usage.cache_read_input_tokens, 0, "这条回复没有缓存命中");
}

/// 终态里的不可落盘块不能吞掉上一条消息的元数据，供应方原因保留原值。
#[tokio::test]
async fn terminal_only_reply_keeps_metadata_on_the_last_writable_block() {
    use model_access_contracts::inference::{ModelReply, ModelUsage, StopReason as ModelStop};
    let model = TestModel(|_| {
        Ok(prepared(|_| {
            futures_util::stream::iter([Chunk::Finish(Ok(ModelReply {
                message_id: None,
                content: vec![
                    replied_text("done"),
                    ContentBlock::RedactedThinking {
                        data: "hidden".into(),
                    },
                ],
                finish: ModelStop::Other("provider_end".into()),
                usage: ModelUsage {
                    input_tokens: 7,
                    ..Default::default()
                },
            }))])
            .boxed()
        }))
    });
    let (plugin_ctx, sessions) = loop_with_sessions(model).await;
    let ids = listen_for_message_ids(&plugin_ctx);
    let report = LoopEngine::new()
        .with_plugin_ctx(plugin_ctx)
        .create(input())
        .unwrap()
        .run()
        .await;
    assert_eq!(report.outcome, LoopOutcome::Completed);
    let appended = sessions.appended();
    assert_eq!(appended.len(), 2);
    let message = &appended[1];
    assert!(!message.head().id.0.is_empty());
    assert_eq!(
        ids.lock().unwrap().as_slice(),
        &[message.head().id.0.clone()]
    );
    let body = message.conversation().unwrap();
    // 流没有响应头且输入未配置模型：与 master 一致，不伪造 providerId / modelId。
    assert!(body.head.meta.get("providerId").is_none());
    assert!(body.head.meta.get("modelId").is_none());
    assert_eq!(body.stop_reason.as_deref(), Some("provider_end"));
    assert_eq!(body.usage.unwrap().input_tokens, 7);
}

/// 失败终态优先用自身的已知用量，流意外中断则使用已收到的用量，不伪造停止原因。
#[tokio::test]
async fn failed_or_truncated_stream_preserves_known_usage() {
    use model_access_contracts::inference::ModelUsage;
    for failed in [true, false] {
        let model = TestModel(move |_| {
            Ok(prepared(move |_| {
                let mut chunks = vec![
                    Chunk::BlockCompleted {
                        block_index: 0,
                        block: replied_text("partial"),
                    },
                    Chunk::Usage(ModelUsage {
                        input_tokens: 5,
                        ..Default::default()
                    }),
                ];
                if failed {
                    let error =
                        core_contracts::ModelFailure::from(core_contracts::ErrorCategory::Internal)
                            .with_usage(Some(ModelUsage {
                                input_tokens: 8,
                                ..Default::default()
                            }));
                    chunks.push(Chunk::Finish(Err(error.into())));
                }
                futures_util::stream::iter(chunks).boxed()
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
        let appended = sessions.appended();
        let body = appended.last().unwrap().conversation().unwrap();
        assert_eq!(body.usage.unwrap().input_tokens, if failed { 8 } else { 5 });
        assert_eq!(
            body.stop_reason.as_deref(),
            Some(if failed {
                "error:Internal"
            } else {
                "truncated"
            }),
            "non-success terminals must carry an explicit stop reason"
        );
    }
}

/// 一次被自动重试取代的回复：第一次尝试写了一个块，第二次尝试给出最终答复。
fn replied_text(body: &str) -> ContentBlock {
    ContentBlock::Text {
        text: body.into(),
        citations: None,
        cache_control: None,
    }
}

fn retried_stream_model() -> impl LlmRuntimeApi + 'static {
    TestModel(|_| {
        Ok(prepared(|_| {
            futures_util::stream::iter(vec![
                start("attempt-1", 1),
                Chunk::BlockCompleted {
                    block_index: 0,
                    block: replied_text("partial"),
                },
                {
                    let Chunk::Start(mut header) = start("attempt-2", 2) else {
                        unreachable!()
                    };
                    header.resolved_model_id = "fallback".into();
                    Chunk::Start(header)
                },
                Chunk::BlockCompleted {
                    block_index: 0,
                    block: replied_text("done"),
                },
                reply(vec![replied_text("done")], 3),
            ])
            .boxed()
        }))
    })
}

/// 重试换掉消息标识时，缓冲的块仍按它自己那次尝试的消息标识写入，用量只落在最后一次尝试上。
#[tokio::test]
async fn a_retried_reply_writes_each_attempt_under_its_own_message_id() {
    let (plugin_ctx, sessions) = loop_with_sessions(retried_stream_model()).await;

    let report = LoopEngine::new()
        .with_plugin_ctx(plugin_ctx)
        .create(input())
        .unwrap()
        .run()
        .await;

    assert_eq!(report.outcome, LoopOutcome::Completed);
    let appended = sessions.appended();
    let assistant: Vec<(&str, bool)> = appended
        .iter()
        .filter(|message| matches!(message, Message::Assistant(_)))
        .map(|message| {
            (
                message.head().id.0.as_str(),
                message
                    .conversation()
                    .is_some_and(|body| body.usage.is_some()),
            )
        })
        .collect();
    assert_eq!(
        assistant,
        [("attempt-1", false), ("attempt-2", true)],
        "被放弃的尝试不带用量，最终答复带用量"
    );
    let identities: Vec<_> = appended
        .iter()
        .filter(|m| matches!(m, Message::Assistant(_)))
        // 测试输入没有配置模型；提供方标识为空时，与 master 一致不写入该键。
        .map(|m| m.head().meta["modelId"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(identities, ["model", "fallback"]);
    let usage = appended
        .last()
        .and_then(|message| message.conversation())
        .and_then(|body| body.usage)
        .expect("最终答复带着用量");
    assert_eq!(usage.input_tokens, 3);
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

/// 会话服务是必需依赖：没有它时运行在写入用户输入处失败，不发出任何模型请求。
#[tokio::test]
async fn a_missing_session_service_fails_the_run_before_any_model_request() {
    let requests = Arc::new(Mutex::new(Vec::new()));
    let seen = requests.clone();
    let model = TestModel(move |_| {
        let seen = seen.clone();
        Ok(prepared(move |call| {
            seen.lock().unwrap().push(outline_blocks(&call.messages));
            futures_util::stream::iter(text_chunks()).boxed()
        }))
    });
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    publish_context(&runtime, TestContext::default()).await;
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

    assert_eq!(report.outcome, LoopOutcome::Failed);
    assert_eq!(report.usage.model_requests, 0);
    assert!(requests.lock().unwrap().is_empty());
    let error = &report.errors[0];
    assert_eq!(error.phase, ErrorPhase::LoopStart);
    assert_eq!(error.reason, LoopErrorReason::HandlerFailed);
}

/// 一次模型回复里每个内容块事件都带同一个消息 ID，它就是模型调用在响应开始时给出的那个。
#[tokio::test]
async fn every_completed_block_of_a_reply_carries_the_message_id_of_the_model_reply() {
    let (plugin_ctx, _sessions) = loop_with_sessions(reasoning_and_text_model()).await;
    let message_ids = listen_for_message_ids(&plugin_ctx);

    let report = LoopEngine::new()
        .with_plugin_ctx(plugin_ctx)
        .create(input())
        .unwrap()
        .run()
        .await;

    assert_eq!(report.outcome, LoopOutcome::Completed);
    assert_eq!(
        message_ids.lock().unwrap().as_slice(),
        [MODEL_MESSAGE_ID; 3],
        "推理块和两个正文块的完成快照都应当带模型调用给出的消息 ID"
    );
}

/// 写入会话的每个模型回复块都带上内容块事件里的消息 ID；用户输入的消息 ID 是受理编号。
#[tokio::test]
async fn model_reply_blocks_are_written_with_the_message_id_of_their_events() {
    let (plugin_ctx, sessions) = loop_with_sessions(reasoning_and_text_model()).await;
    let message_ids = listen_for_message_ids(&plugin_ctx);

    let report = LoopEngine::new()
        .with_plugin_ctx(plugin_ctx)
        .create(input())
        .unwrap()
        .run()
        .await;

    assert_eq!(report.outcome, LoopOutcome::Completed);
    let event_message_id = message_ids.lock().unwrap()[0].clone();
    assert_eq!(event_message_id, MODEL_MESSAGE_ID);
    let appended = sessions.appended();
    let outline: Vec<String> = appended.iter().map(outline).collect();
    assert_eq!(
        outline,
        [
            "User:text",
            "Assistant:thinking",
            "Assistant:text",
            "Assistant:text",
        ]
    );
    for message in appended
        .iter()
        .filter(|message| matches!(message, Message::Assistant(_)))
    {
        assert_eq!(
            message.head().id.0,
            event_message_id,
            "模型回复块写入会话时应当带上内容块事件里的消息 ID"
        );
    }
    for message in appended
        .iter()
        .filter(|message| matches!(message, Message::User(_)))
    {
        assert_eq!(
            message.head().id.0,
            "sub",
            "用户输入的消息 ID 是受理编号，与回执和事件里的标识一致"
        );
    }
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
    assert!(second.iter().any(
        |block| matches!(block, ContentBlock::ToolResult { tool_use_id, .. } if tool_use_id == "a")
    ));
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
            .all(|message| !matches!(message, Message::Tool(_))),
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
            seen.lock().unwrap().push(outline_blocks(&call.messages));
            futures_util::stream::iter(text_chunks()).boxed()
        }))
    });
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let mut context = TestContext::default();
    context.history = history_with_tool_exchange(true);
    publish_context(&runtime, context.clone()).await;
    context.attach_sessions(&publish_sessions(&runtime).await);
    publish_model(&runtime, model).await;
    let (plugin_ctx, _fiber) = loop_context(
        &runtime,
        InjectSpec::none()
            .require::<ContextService>()
            .require::<LlmRuntimeService>()
            .require::<SessionService>(),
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
    assert_eq!(
        requests[0]
            .iter()
            .filter(|block| matches!(block, ContentBlock::ToolResult { .. }))
            .count(),
        1,
        "完整交换不得再补未知结果"
    );
}

/// 历史里只有工具调用、没有结果时，装配上下文保留调用并补显式的未知结果。
#[tokio::test]
async fn sdv_an_unanswered_tool_call_is_closed_as_outcome_unknown() {
    let requests = Arc::new(Mutex::new(Vec::new()));
    let seen = requests.clone();
    let model = TestModel(move |_| {
        let seen = seen.clone();
        Ok(prepared(move |call| {
            seen.lock().unwrap().push(outline_blocks(&call.messages));
            futures_util::stream::iter(text_chunks()).boxed()
        }))
    });
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let mut context = TestContext::default();
    context.history = history_with_tool_exchange(false);
    publish_context(&runtime, context.clone()).await;
    context.attach_sessions(&publish_sessions(&runtime).await);
    publish_model(&runtime, model).await;
    let (plugin_ctx, _fiber) = loop_context(
        &runtime,
        InjectSpec::none()
            .require::<ContextService>()
            .require::<LlmRuntimeService>()
            .require::<SessionService>(),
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
    assert_eq!(requests[0].len(), 2);
    assert!(matches!(
        &requests[0][0],
        ContentBlock::ToolUse { id, .. } if id == "old"
    ));
    assert!(matches!(
        &requests[0][1],
        ContentBlock::ToolResult {
            tool_use_id,
            content: Some(MessageContent::Text(text)),
            is_error: Some(true),
            ..
        } if tool_use_id == "old" && text == "tool outcome unknown"
    ));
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

/// 回复已经开始但尚未完成时被取消：先发出开始标记，等取消后再给取消终态。
fn started_waiting_model(started: Arc<tokio::sync::Notify>) -> impl LlmRuntimeApi + 'static {
    TestModel(move |_| {
        let started = started.clone();
        Ok(prepared(move |call| {
            futures_util::stream::once(async move {
                started.notify_one();
                start(MODEL_MESSAGE_ID, 1)
            })
            .chain(futures_util::stream::once(async move {
                call.signal.cancelled().await;
                Chunk::Finish(Err(core_contracts::ErrorCategory::Cancelled.into()))
            }))
            .boxed()
        }))
    })
}

/// 模型请求一直不返回：它开始后通知测试，然后等待运行被取消。
fn waiting_model(started: Arc<tokio::sync::Notify>) -> impl LlmRuntimeApi + 'static {
    TestModel(move |_| {
        let started = started.clone();
        Ok(prepared(move |call| {
            futures_util::stream::once(async move {
                started.notify_one();
                call.signal.cancelled().await;
                Chunk::Finish(Err(core_contracts::ErrorCategory::Cancelled.into()))
            })
            .boxed()
        }))
    })
}

/// 回复已经开始后中止：对外发布一次明确的中止终态，不能泄露内部流取消文案。
#[tokio::test]
async fn an_abort_after_model_reply_started_emits_an_aborted_reply_end() {
    let started = Arc::new(tokio::sync::Notify::new());
    let (plugin_ctx, _sessions) = loop_with_sessions(started_waiting_model(started.clone())).await;
    let completed = Arc::new(Mutex::new(None));
    let sink = completed.clone();
    plugin_ctx
        .on(Listener::<LlmReplyCompletedEvent>::sync(move |_, event| {
            *sink.lock().unwrap() = Some((
                event.properties.outcome.clone(),
                event
                    .meta
                    .tags
                    .as_ref()
                    .and_then(|tags| tags.get("reply_aborted"))
                    .cloned(),
            ));
            Ok(())
        }))
        .unwrap();
    let handle = Arc::new(
        LoopEngine::new()
            .with_plugin_ctx(plugin_ctx)
            .create(input())
            .unwrap(),
    );
    let running = Arc::clone(&handle);
    let task = tokio::spawn(async move { running.run().await });
    started.notified().await;
    assert_eq!(handle.abort(), AbortResult::Accepted);
    let report = tokio::time::timeout(std::time::Duration::from_secs(5), task)
        .await
        .expect("the aborted run did not end")
        .unwrap();
    assert_eq!(report.outcome, LoopOutcome::Interrupted);
    assert!(matches!(
        completed.lock().unwrap().clone(),
        Some((
            LlmReplyOutcome::Failed { .. },
            Some(tag),
        )) if tag == "true"
    ));
}

/// 模型生成期间被中止：没有工具结果，会话里只多一条终止说明。
#[tokio::test]
async fn an_abort_during_model_generation_writes_only_the_interruption_notice() {
    let started = Arc::new(tokio::sync::Notify::new());
    let (plugin_ctx, sessions) = loop_with_sessions(waiting_model(started.clone())).await;
    let handle = Arc::new(
        LoopEngine::new()
            .with_plugin_ctx(plugin_ctx)
            .create(input())
            .unwrap(),
    );
    let running = Arc::clone(&handle);
    let task = tokio::spawn(async move { running.run().await });
    started.notified().await;
    assert_eq!(handle.abort(), AbortResult::Accepted);
    let report = tokio::time::timeout(std::time::Duration::from_secs(5), task)
        .await
        .expect("the aborted run did not end")
        .unwrap();

    assert_eq!(report.outcome, LoopOutcome::Interrupted);
    assert!(!report.turns[0].succeeded);
    let outline: Vec<String> = sessions.appended().iter().map(outline).collect();
    assert_eq!(outline, ["User:text", "User:text"]);
}

/// 会话里终止说明的条数：合成的用户消息，正文是终止说明。
fn notices(sessions: &RecordingSessions) -> usize {
    sessions
        .appended()
        .iter()
        .filter(|message| {
            matches!(message, Message::User(body) if body.synthesized)
                && matches!(
                    message.blocks(),
                    [MessageBlock::Text { text }] if text == "[Request interrupted by user]"
                )
        })
        .count()
}

/// 结算钩子：进入时通知测试；`hold` 为真时等到运行被取消才返回，用来在结算期间受理中止。
#[derive(Default)]
struct FinalizeGate {
    started: tokio::sync::Notify,
    hold: AtomicBool,
}
impl LoopExtension for FinalizeGate {
    fn finalize<'a>(&'a self, ctx: &'a mut LoopContext) -> HookFuture<'a, ()> {
        Box::pin(async move {
            self.started.notify_one();
            if self.hold.load(Ordering::SeqCst) {
                ctx.cancelled().await;
            }
            Ok(())
        })
    }
}

/// 两轮之间被中止：第 1 轮正常结算、续推已允许，在开启第 2 轮之前中止被受理。
/// 这段时间没有轮次结算，终止说明由运行结束前的补写完成，并且只写一条。
#[tokio::test]
async fn an_abort_between_turns_is_written_as_one_interruption_notice() {
    let finalized = Arc::new(FinalizeGate::default());
    let waiting = Arc::new(tokio::sync::Notify::new());
    let (plugin_ctx, sessions) = loop_with_sessions(tool_then_wait(waiting)).await;
    let handle = Arc::new(
        LoopEngine::new()
            .with_plugin_ctx(plugin_ctx)
            .with_extension(finalized.clone())
            .create(input())
            .unwrap(),
    );
    let running = Arc::clone(&handle);
    let task = tokio::spawn(async move { running.run().await });
    tokio::time::timeout(
        std::time::Duration::from_secs(5),
        finalized.started.notified(),
    )
    .await
    .expect("the first turn was not finalized");
    // 结算钩子在终止说明之前运行，此时还没有中止，第 1 轮的结算不写终止说明；
    // 引擎在开启下一轮之前会让出执行，中止正好落在两轮之间。
    assert_eq!(handle.abort(), AbortResult::Accepted);
    let report = tokio::time::timeout(std::time::Duration::from_secs(5), task)
        .await
        .expect("the aborted run did not end")
        .unwrap();

    assert_eq!(report.outcome, LoopOutcome::Interrupted);
    assert_eq!(
        report.turns.len(),
        1,
        "the abort was accepted before the second turn opened"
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
        "the notice follows the first turn and nothing else is written"
    );
    assert_eq!(notices(&sessions), 1, "the notice is written exactly once");
}

/// 结算钩子里才受理的中止：带会话服务时，终止说明在轮次结算处写入。
#[tokio::test]
async fn a_late_abort_in_finalize_writes_the_interruption_notice() {
    let gate = Arc::new(FinalizeGate {
        hold: AtomicBool::new(true),
        ..Default::default()
    });
    let (plugin_ctx, sessions) = loop_with_sessions(reasoning_and_text_model()).await;
    let handle = Arc::new(
        LoopEngine::new()
            .with_plugin_ctx(plugin_ctx)
            .with_extension(gate.clone())
            .create(input())
            .unwrap(),
    );
    let running = Arc::clone(&handle);
    let task = tokio::spawn(async move { running.run().await });
    tokio::time::timeout(std::time::Duration::from_secs(5), gate.started.notified())
        .await
        .expect("finalize was not reached");
    assert_eq!(handle.abort(), AbortResult::Accepted);
    let report = tokio::time::timeout(std::time::Duration::from_secs(5), task)
        .await
        .expect("the aborted run did not end")
        .unwrap();

    assert_eq!(report.outcome, LoopOutcome::Interrupted);
    assert!(report.turns[0].finalize_complete);
    let outline: Vec<String> = sessions.appended().iter().map(outline).collect();
    assert_eq!(
        outline.last().map(String::as_str),
        Some("User:text"),
        "the notice is the last message: {outline:?}"
    );
    assert_eq!(notices(&sessions), 1, "the notice is written exactly once");
}

/// 终止说明写入失败：记为结算阶段不可重试的错误，运行仍以被中断结束，并且只记一次。
///
/// 模型请求正常完成、在结算钩子里受理中止：报告里除终止说明之外没有别的出错来源，
/// 所以可以要求整份报告恰好一条错误。
#[tokio::test]
async fn a_refused_interruption_notice_is_one_finalize_error() {
    let gate = Arc::new(FinalizeGate {
        hold: AtomicBool::new(true),
        ..Default::default()
    });
    let (plugin_ctx, sessions) = loop_with_sessions(final_answer_model()).await;
    let handle = Arc::new(
        LoopEngine::new()
            .with_plugin_ctx(plugin_ctx)
            .with_extension(gate.clone())
            .create(input())
            .unwrap(),
    );
    let running = Arc::clone(&handle);
    let task = tokio::spawn(async move { running.run().await });
    tokio::time::timeout(std::time::Duration::from_secs(5), gate.started.notified())
        .await
        .expect("finalize was not reached");
    // 等终态答复写入后再拒绝追加，确保失败的是中止说明。
    let written = sessions.appended();
    assert_eq!(
        written.iter().map(outline).collect::<Vec<_>>(),
        ["User:text", "Assistant:text"]
    );
    assert!(matches!(
        written[1].blocks(),
        [MessageBlock::Text { text }] if text == "done"
    ));
    let attempts = sessions.expected_revisions().len();
    sessions.refuse_appends();
    assert_eq!(handle.abort(), AbortResult::Accepted);
    let report = tokio::time::timeout(std::time::Duration::from_secs(5), task)
        .await
        .expect("the aborted run did not end")
        .unwrap();

    assert_eq!(report.outcome, LoopOutcome::Interrupted);
    assert_eq!(
        report.errors.len(),
        1,
        "only the refused notice is an error: {:?}",
        report
            .errors
            .iter()
            .map(|error| (&error.phase, &error.reason))
            .collect::<Vec<_>>()
    );
    let error = &report.errors[0];
    assert_eq!(error.phase, ErrorPhase::Finalize);
    assert_eq!(error.reason, LoopErrorReason::HandlerFailed);
    assert!(!error.retryable);
    assert!(
        error.message.contains("interruption notice"),
        "{}",
        error.message
    );
    assert_eq!(sessions.expected_revisions().len(), attempts + 1);
    assert_eq!(sessions.appended().len(), written.len());
    assert_eq!(notices(&sessions), 0);
}

/// 第 1 次请求返回一个工具调用，之后的请求一直不返回：开始后通知测试，然后等待运行被取消。
fn tool_then_wait(started: Arc<tokio::sync::Notify>) -> impl LlmRuntimeApi + 'static {
    let first = Arc::new(AtomicBool::new(true));
    TestModel(move |_| {
        let (first, started) = (first.clone(), started.clone());
        Ok(prepared(move |call| {
            if first.swap(false, Ordering::SeqCst) {
                return futures_util::stream::iter(tool_call_chunks()).boxed();
            }
            futures_util::stream::once(async move {
                started.notify_one();
                call.signal.cancelled().await;
                Chunk::Finish(Err(core_contracts::ErrorCategory::Cancelled.into()))
            })
            .boxed()
        }))
    })
}

/// 终止说明的写入超过结算时限：记一条结算阶段的错误，运行仍然以被中断结束。
#[tokio::test]
async fn an_interruption_notice_that_exceeds_the_time_limit_is_reported() {
    let started = Arc::new(tokio::sync::Notify::new());
    let (plugin_ctx, sessions) = loop_with_sessions(waiting_model(started.clone())).await;
    let handle = Arc::new(
        LoopEngine::new()
            .with_plugin_ctx(plugin_ctx)
            .create(input())
            .unwrap(),
    );
    let running = Arc::clone(&handle);
    let task = tokio::spawn(async move { running.run().await });
    started.notified().await;
    sessions.delay_appends(std::time::Duration::from_secs(10));
    assert_eq!(handle.abort(), AbortResult::Accepted);
    let report = tokio::time::timeout(std::time::Duration::from_secs(8), task)
        .await
        .expect("the loop did not give up on the interruption notice")
        .unwrap();

    assert_eq!(report.outcome, LoopOutcome::Interrupted);
    // 模型生成期间被中止：被取消的模型请求本身记一条错误，终止说明的写入另记一条。
    assert_eq!(report.errors.len(), 2);
    assert_eq!(report.errors[0].phase, ErrorPhase::ModelRequest);
    assert_eq!(report.errors[0].reason, LoopErrorReason::Cancelled);
    assert_eq!(report.errors[1].phase, ErrorPhase::Finalize);
    assert_eq!(report.errors[1].reason, LoopErrorReason::HandlerFailed);
    assert!(report.errors[1].message.contains("interruption notice"));
    assert!(report.errors[1].message.contains("time limit"));
    let outline: Vec<String> = sessions.appended().iter().map(outline).collect();
    assert_eq!(outline, ["User:text"], "only the user input was written");
}

/// Waterfall 监听器改写的 prompt 取代本 Run 的用户输入：会话里写入的是改写后的文本。
#[tokio::test]
async fn a_prompt_waterfall_listener_can_override_the_prompt() {
    let (plugin_ctx, sessions) = loop_with_sessions(reasoning_and_text_model()).await;
    plugin_ctx
        .on::<LoopPromptWaterfall>(Listener::around(|_, mut args: LoopPromptArgs, next| {
            Box::pin(async move {
                args.prompt = Prompt::text("rewritten by the listener");
                next.run(args).await
            })
        }))
        .unwrap();

    let report = LoopEngine::new()
        .with_plugin_ctx(plugin_ctx)
        .create(input())
        .unwrap()
        .run()
        .await;

    assert_eq!(report.outcome, LoopOutcome::Completed);
    let user_input = sessions
        .appended()
        .into_iter()
        .find(|message| matches!(message, Message::User(_)))
        .expect("the run writes its user input to the session");
    assert!(
        user_input.blocks().iter().any(|block| {
            matches!(block, MessageBlock::Text { text } if text == "rewritten by the listener")
        }),
        "the session must keep the rewritten prompt, got {:?}",
        user_input.blocks()
    );
}

/// 监听器在输入落库前拒绝本次用户输入：不写会话、不开启轮次，报告记录拒绝原因。
#[tokio::test]
async fn a_prompt_waterfall_listener_can_abort_the_run_before_session_append() {
    let (plugin_ctx, sessions) = loop_with_sessions(reasoning_and_text_model()).await;
    plugin_ctx
        .on::<LoopPromptWaterfall>(Listener::around(|_, _args: LoopPromptArgs, _next| {
            Box::pin(async move {
                Ok(LoopPromptOutput::Abort {
                    reason: Some("prompt rejected".to_owned()),
                })
            })
        }))
        .unwrap();

    let report = LoopEngine::new()
        .with_plugin_ctx(plugin_ctx)
        .create(input())
        .unwrap()
        .run()
        .await;

    assert_eq!(report.outcome, LoopOutcome::Stopped);
    assert_eq!(report.turns, Vec::new());
    assert_eq!(report.usage.model_requests, 0);
    assert_eq!(report.first_message_id, None);
    assert!(
        sessions.appended().is_empty(),
        "the rejected prompt is not persisted"
    );
    assert_eq!(report.errors.len(), 1);
    assert_eq!(report.errors[0].phase, ErrorPhase::LoopStart);
    assert_eq!(report.errors[0].reason, LoopErrorReason::BeforeHook);
    assert_eq!(report.errors[0].message, "prompt rejected");
}

/// 装配宿主：上下文、模型和会话服务的替身；请求从会话已写入的消息装配。
async fn loop_with_session_backed_context(
    model: impl LlmRuntimeApi + 'static,
) -> (PluginRunContext, RecordingSessions) {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let context = TestContext::default();
    publish_context(&runtime, context.clone()).await;
    publish_model(&runtime, model).await;
    let sessions = publish_sessions(&runtime).await;
    context.attach_sessions(&sessions);
    let (plugin_ctx, _fiber) = loop_context(
        &runtime,
        InjectSpec::none()
            .require::<ContextService>()
            .require::<LlmRuntimeService>()
            .require::<SessionService>(),
    )
    .await;
    (plugin_ctx, sessions)
}

/// 登记一个监听器：第 1 轮要求继续并附带 `input`，之后的询问交给后续监听器。
fn continue_once_with(plugin_ctx: &PluginRunContext, input: Option<&str>) {
    let text = input.map(str::to_owned);
    plugin_ctx
        .on::<LoopContinuationWaterfall>(Listener::around(
            move |_, ask: LoopContinuationInput, next| {
                let text = text.clone();
                Box::pin(async move {
                    if ask.turn_count == 1 {
                        Ok(Continuation {
                            is_continue: true,
                            source: "reviewer".into(),
                            reason: "go on".into(),
                            input: text,
                        })
                    } else {
                        next.run(ask).await
                    }
                })
            },
        ))
        .unwrap();
}

/// 一次模型请求里各条消息的正文；没有正文的消息不产生条目。
fn request_texts(call: &AdapterCall) -> Vec<String> {
    call.messages
        .iter()
        .filter_map(|message| match &message.content {
            MessageContent::Text(text) => Some(text.clone()),
            MessageContent::Blocks(blocks) => Some(
                blocks
                    .iter()
                    .filter_map(|block| match block {
                        ContentBlock::Text { text, .. } => Some(text.clone()),
                        _ => None,
                    })
                    .collect::<Vec<_>>()
                    .join("\n"),
            ),
        })
        .collect()
}

/// 监听器要求继续并附带输入：追加输入作为一条静音的用户消息写入会话，第 2 轮的请求带着它。
#[tokio::test]
async fn a_continuation_input_is_written_as_a_muted_user_message_and_reaches_the_next_request() {
    let requests = Arc::new(Mutex::new(Vec::<Vec<String>>::new()));
    let seen = requests.clone();
    let model = TestModel(move |_| {
        let seen = seen.clone();
        Ok(prepared(move |call| {
            seen.lock().unwrap().push(request_texts(&call));
            futures_util::stream::iter(text_chunks()).boxed()
        }))
    });
    let (plugin_ctx, sessions) = loop_with_session_backed_context(model).await;
    continue_once_with(&plugin_ctx, Some("answer part two"));
    let handle = LoopEngine::new()
        .with_plugin_ctx(plugin_ctx)
        .create(input())
        .unwrap();

    let report = handle.run().await;

    assert_eq!(report.outcome, LoopOutcome::Completed);
    assert_eq!(report.turns.len(), 2);
    let appended = sessions.appended();
    let written = appended
        .iter()
        .find(|message| {
            message.head().meta.get("agentContinuation") == Some(&serde_json::json!("reviewer"))
        })
        .expect("the continuation input is written to the session");
    let Message::User(body) = written else {
        panic!("the continuation input is a user message: {written:?}");
    };
    assert!(written.head().is_mute && body.synthesized);
    let requests = requests.lock().unwrap();
    let second = requests.last().expect("the second request was made");
    assert!(
        second.iter().any(|text| text == "answer part two"),
        "the second request carries the continuation input: {second:?}"
    );
}

/// 追加输入只有空白时视为没有附带输入：不写入会话，但仍然进入下一轮。
#[tokio::test]
async fn a_blank_continuation_input_is_not_written() {
    let requests = Arc::new(Mutex::new(Vec::<Vec<String>>::new()));
    let seen = requests.clone();
    let model = TestModel(move |_| {
        let seen = seen.clone();
        Ok(prepared(move |call| {
            seen.lock().unwrap().push(request_texts(&call));
            futures_util::stream::iter(text_chunks()).boxed()
        }))
    });
    let (plugin_ctx, sessions) = loop_with_session_backed_context(model).await;
    continue_once_with(&plugin_ctx, Some("  \n "));
    let handle = LoopEngine::new()
        .with_plugin_ctx(plugin_ctx)
        .create(input())
        .unwrap();

    let report = handle.run().await;

    assert_eq!(report.outcome, LoopOutcome::Completed);
    assert_eq!(report.turns.len(), 2);
    assert!(
        sessions
            .appended()
            .iter()
            .all(|message| !message.head().meta.contains_key("agentContinuation")),
        "a blank continuation input is not written"
    );
    // 只检查会话里没有带标记的消息还不够：实现如果写入了空白文字但没有加标记，上面的断言仍然成立。
    // 所以再核对第 2 轮的请求里没有这段空白文字。
    let requests = requests.lock().unwrap();
    let second = requests.last().expect("the second request was made");
    assert!(
        second.iter().all(|text| text != "  \n "),
        "the second request does not carry a blank continuation input: {second:?}"
    );
}

/// 模型请求出错后扩展要求继续并附带输入：追加输入进入重试那一轮的请求。
#[tokio::test]
async fn a_continuation_input_is_also_delivered_after_a_failed_turn() {
    let requests = Arc::new(Mutex::new(Vec::<Vec<String>>::new()));
    let seen = requests.clone();
    let model = TestModel({
        let failed = Arc::new(AtomicBool::new(true));
        move |_| {
            let (failed, seen) = (failed.clone(), seen.clone());
            let first = failed.swap(false, Ordering::SeqCst);
            Ok(prepared(move |call| {
                seen.lock().unwrap().push(request_texts(&call));
                if first {
                    let error =
                        core_contracts::ModelFailure::from(core_contracts::ErrorCategory::Internal)
                            .with_usage(Some(
                                model_access_contracts::inference::ModelUsage::default(),
                            ));
                    futures_util::stream::iter([Chunk::Finish(Err(error.into()))]).boxed()
                } else {
                    futures_util::stream::iter(text_chunks()).boxed()
                }
            }))
        }
    });
    let (plugin_ctx, _sessions) = loop_with_session_backed_context(model).await;
    continue_once_with(&plugin_ctx, Some("try again, the file exists now"));
    let handle = LoopEngine::new()
        .with_plugin_ctx(plugin_ctx)
        .create(input())
        .unwrap();

    let report = handle.run().await;

    assert_eq!(report.outcome, LoopOutcome::Completed);
    assert_eq!(report.turns.len(), 2);
    // 第 1 轮必须确实出错了，否则这个测试与“正常结束后继续”的测试没有区别。
    assert!(!report.turns[0].succeeded, "the first turn failed");
    let requests = requests.lock().unwrap();
    let second = requests.last().expect("the retry request was made");
    assert!(
        second
            .iter()
            .any(|text| text == "try again, the file exists now"),
        "the retry request carries the continuation input: {second:?}"
    );
}

/// 追加输入写入会话失败：记一条续推阶段的错误，运行以失败结束，不进入下一轮。
#[tokio::test]
async fn a_continuation_input_that_cannot_be_written_fails_the_run() {
    let (plugin_ctx, sessions) = loop_with_session_backed_context(reasoning_and_text_model()).await;
    continue_once_with(&plugin_ctx, Some("answer part two"));
    // 用户输入、思考块、两个正文块各写一条；第 5 条是追加输入，让它写入失败。
    sessions.refuse_appends_after(4);
    let handle = LoopEngine::new()
        .with_plugin_ctx(plugin_ctx)
        .create(input())
        .unwrap();

    let report = handle.run().await;

    assert_eq!(report.outcome, LoopOutcome::Failed);
    assert_eq!(report.turns.len(), 1, "no second turn is opened");
    // 写入失败之前已经写入会话的消息保持不变，这也说明被拒绝的是追加输入那一次写入。
    let written: Vec<String> = sessions.appended().iter().map(outline).collect();
    assert_eq!(
        written,
        [
            "User:text",
            "Assistant:thinking",
            "Assistant:text",
            "Assistant:text"
        ],
        "the messages written before the failure are kept"
    );
    let continuation_errors: Vec<_> = report
        .errors
        .iter()
        .filter(|error| error.phase == ErrorPhase::Continuation)
        .collect();
    assert_eq!(continuation_errors.len(), 1, "{:?}", report.errors);
    assert_eq!(
        continuation_errors[0].reason,
        LoopErrorReason::ContinuationFailed
    );
}

/// 续推次数已用完：扩展要求继续并附带输入时按预算停止，追加输入不写入会话。
#[tokio::test]
async fn a_continuation_input_is_not_written_when_the_continuation_budget_is_used_up() {
    let (plugin_ctx, sessions) = loop_with_session_backed_context(reasoning_and_text_model()).await;
    continue_once_with(&plugin_ctx, Some("answer part two"));
    let input = LoopInput {
        limits: LoopLimits {
            max_continuations: Some(0),
            ..Default::default()
        },
        ..input()
    };
    let handle = LoopEngine::new()
        .with_plugin_ctx(plugin_ctx)
        .create(input)
        .unwrap();

    let report = handle.run().await;

    assert_eq!(report.outcome, LoopOutcome::Stopped);
    assert_eq!(report.stop_reason, Some(StopReason::MaxContinuations));
    assert_eq!(report.turns.len(), 1);
    // 追加输入之前写入了 4 条消息：用户输入、思考块、两个正文块。续推次数用完时不再写入任何消息。
    assert_eq!(sessions.appended().len(), 4);
}

/// 监听器要求继续但没有附带输入：不写入会话，仍然进入下一轮。
#[tokio::test]
async fn a_continuation_without_input_is_not_written() {
    let (plugin_ctx, sessions) = loop_with_session_backed_context(reasoning_and_text_model()).await;
    continue_once_with(&plugin_ctx, None);
    let handle = LoopEngine::new()
        .with_plugin_ctx(plugin_ctx)
        .create(input())
        .unwrap();

    let report = handle.run().await;

    assert_eq!(report.outcome, LoopOutcome::Completed);
    assert_eq!(report.turns.len(), 2);
    // 没有附带输入时不写入消息：两轮各写入用户输入或模型回复，共 7 条（第 1 轮 4 条，第 2 轮 3 条）。
    assert_eq!(sessions.appended().len(), 7);
}

/// 正常结束的轮次上续推 waterfall 自己出错：按不继续处理，运行完成，不写续推记录。
#[tokio::test]
async fn a_continuation_waterfall_error_after_a_final_answer_still_completes() {
    let (plugin_ctx, _sessions) =
        loop_with_session_backed_context(reasoning_and_text_model()).await;
    plugin_ctx
        .on::<LoopContinuationWaterfall>(Listener::around(|_, _, _| {
            Box::pin(async { Err(CallbackError::new("continuation failed")) })
        }))
        .unwrap();
    let handle = LoopEngine::new()
        .with_plugin_ctx(plugin_ctx)
        .create(input())
        .unwrap();

    let report = handle.run().await;

    assert_eq!(report.outcome, LoopOutcome::Completed);
    assert_eq!(report.turns.len(), 1);
    assert!(
        report.continuation_history.is_empty(),
        "a failed waterfall forms no decision, so nothing is recorded"
    );
    let continuation_errors: Vec<_> = report
        .errors
        .iter()
        .filter(|error| error.phase == ErrorPhase::Continuation)
        .collect();
    assert_eq!(continuation_errors.len(), 1, "{:?}", report.errors);
    assert_eq!(
        continuation_errors[0].reason,
        LoopErrorReason::ContinuationFailed
    );
}

/// 仅用基线已有夹具：同样的模型正常返回，唯一变量是是否允许最后一块写入。
#[tokio::test]
async fn known_usage_is_independent_of_last_block_persistence() {
    let mut samples = Vec::new();
    for refuse_last in [false, true] {
        let (ctx, sessions) = loop_with_sessions(reasoning_and_text_model()).await;
        if refuse_last {
            sessions.refuse_appends_after(3);
        }
        let report = LoopEngine::new()
            .with_plugin_ctx(ctx)
            .create(input())
            .unwrap()
            .run()
            .await;
        assert_eq!(
            report.outcome,
            if refuse_last {
                LoopOutcome::Failed
            } else {
                LoopOutcome::Completed
            }
        );
        assert_eq!(report.turns.len(), 1);
        assert_eq!(sessions.appended().len(), if refuse_last { 3 } else { 4 });
        if refuse_last {
            assert_eq!(report.errors[0].phase, ErrorPhase::ModelRequest);
        }
        let turn = &report.turns[0];
        assert_eq!(report.usage, turn.usage);
        samples.push((
            turn.model_submitted,
            report.usage.model_requests,
            report.usage.prompt_tokens,
        ));
    }
    assert_eq!(samples, [(true, 1, 1); 2], "末块允许写入、末块拒绝写入");
}

#[path = "loop_session_append/attempts.rs"]
mod attempts;
