//! 验证 Loop 在读取模型流时发布的模型回复事件：响应开始时认定这条回复，每次尝试都发布一条
//! 说明结果的结束事件，以及内容块的完整状态和小块事件。

#[path = "support/loop_services.rs"]
mod loop_services;

#[path = "loop_part_events/public_envelopes.rs"]
mod public_envelopes;

use agent_runtime_contracts::execution_and_scheduling::*;
use agent_runtime_contracts::services::execution_and_scheduling::events::{
    LlmBlockContent, LlmBlockReceivedEvent, LlmChunkField, LlmChunkReceivedEvent,
    LlmReplyCompletedEvent, LlmReplyOutcome, LlmReplyStartedEvent,
};
use agent_runtime_contracts::services::execution_and_scheduling::{LoopFactory, LoopHandle};
use codeagent_plugin_agent_runtime::v2::loop_runtime::*;
use cordis_plugin_sdk::{InjectSpec, Listener, Runtime};
use core_contracts::ErrorCategory;
use futures_util::StreamExt;
use loop_services::{
    ContextService, SessionService, TestModel, loop_context, prepared, publish_model,
    publish_session_backed_context, tool_block,
};
use model_access_contracts::inference::{
    AdapterCall, Chunk, ContentBlock, LlmRuntimeApi, PrepareCallOptions, ReasoningDelta,
    ToolCallDelta,
};
use model_access_contracts::services::LlmRuntimeService;
use std::sync::{Arc, Mutex};

/// 监听器记录的四个模型回复事件，各自按发布顺序排列。
#[derive(Clone, Debug, Default)]
struct Seen {
    /// (消息标识, 提供方, 模型, 模式)
    started: Vec<(String, String, String, String)>,
    /// (消息标识, 结果名, 失败原因或放弃原因)
    completed: Vec<(String, &'static str, String)>,
    /// (消息标识, 内容块标识, 内容种类)
    blocks: Vec<(String, String, &'static str)>,
    /// (内容块标识, 字段)
    chunks: Vec<(String, LlmChunkField)>,
    chunk_messages: Vec<String>,
    /// 所有公开回复事件的统一发布顺序。
    timeline: Vec<&'static str>,
}

impl Seen {
    /// `part_id` 这个内容块的条目，按发布顺序。
    fn blocks_of<'a>(&'a self, part_id: &'a str) -> Vec<(&'a str, &'static str)> {
        self.blocks
            .iter()
            .filter(|(_, block, _)| block == part_id)
            .map(|(_, _, kind)| (part_id, *kind))
            .collect()
    }

    /// 每条回复结束事件的消息标识和结果名，按发布顺序。
    fn outcomes(&self) -> Vec<(&str, &'static str)> {
        self.completed
            .iter()
            .map(|(message_id, outcome, _)| (message_id.as_str(), *outcome))
            .collect()
    }
}

fn block_kind(content: &LlmBlockContent) -> &'static str {
    match content {
        LlmBlockContent::Text { .. } => "Text",
        LlmBlockContent::Reasoning { .. } => "Reasoning",
        LlmBlockContent::Tool { .. } => "Tool",
    }
}

fn outcome_name(outcome: &LlmReplyOutcome) -> &'static str {
    match outcome {
        LlmReplyOutcome::Completed => "Completed",
        LlmReplyOutcome::Abandoned { .. } => "Abandoned",
        LlmReplyOutcome::Failed { .. } => "Failed",
    }
}

/// 结束事件里带的原因：失败为错误说明，放弃为放弃原因，成功为空。
fn outcome_detail(outcome: &LlmReplyOutcome) -> String {
    match outcome {
        LlmReplyOutcome::Completed => String::new(),
        LlmReplyOutcome::Abandoned { reason } => reason.clone(),
        LlmReplyOutcome::Failed { error } => error.clone(),
    }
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
        prompt: Prompt::text("hello"),
        cancellation: Default::default(),
        origin: InputOrigin::User,
        limits: LoopLimits::default(),
    }
}

/// 带给定限额的运行输入：限额随输入交给 Loop，对这一次 Run 生效。
fn limited(limits: LoopLimits) -> LoopInput {
    LoopInput { limits, ..input() }
}

/// 一段正文块的模型流：响应开始、块开始、两个增量、块完成、成功终态。
fn text_stream() -> Vec<Chunk> {
    let text = ContentBlock::Text {
        text: "hello world".into(),
        citations: None,
        cache_control: None,
    };
    vec![
        start(1),
        Chunk::BlockStart {
            block_index: 0,
            r#type: model_access_contracts::inference::ContentBlockType::Text,
        },
        Chunk::TextDelta {
            block_index: 0,
            text: "hello ".into(),
        },
        Chunk::TextDelta {
            block_index: 0,
            text: "world".into(),
        },
        Chunk::BlockCompleted {
            block_index: 0,
            block: text.clone(),
        },
        loop_services::reply(vec![text], 1),
    ]
}

/// 模型调用为一次回复给出的消息标识。
const MESSAGE_ID: &str = "3f9c1a7b-2d4e-4c8e-9a1b-0c5d6e7f8a9b";

/// 一次模型回复的开始标记；`attempt` 是这次尝试的标识。
fn start(attempt: u32) -> Chunk {
    start_as(attempt, MESSAGE_ID)
}

/// 一次模型回复的开始标记，消息标识由调用方指定；重试的每次尝试有自己的消息标识。
fn start_as(attempt: u32, message_id: &str) -> Chunk {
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

/// 订阅模型回复的四个事件，按发布顺序记进同一份记录。
fn listen(ctx: &cordis_plugin_sdk::PluginRunContext) -> Arc<Mutex<Seen>> {
    let seen = Arc::new(Mutex::new(Seen::default()));
    {
        let sink = Arc::clone(&seen);
        ctx.on(Listener::<LlmReplyStartedEvent>::sync(move |_, payload| {
            let mut seen = sink.lock().unwrap();
            seen.timeline.push("started");
            seen.started.push((
                payload.properties.message_id,
                payload.properties.provider_id,
                payload.properties.model_id,
                payload.properties.mode,
            ));
            Ok(())
        }))
        .unwrap();
    }
    {
        let sink = Arc::clone(&seen);
        ctx.on(Listener::<LlmReplyCompletedEvent>::sync(
            move |_, payload| {
                let mut seen = sink.lock().unwrap();
                seen.timeline.push("completed");
                seen.completed.push((
                    payload.properties.message_id,
                    outcome_name(&payload.properties.outcome),
                    outcome_detail(&payload.properties.outcome),
                ));
                Ok(())
            },
        ))
        .unwrap();
    }
    {
        let sink = Arc::clone(&seen);
        ctx.on(Listener::<LlmBlockReceivedEvent>::sync(
            move |_, payload| {
                let mut seen = sink.lock().unwrap();
                seen.timeline.push("block");
                seen.blocks.push((
                    payload.properties.block.message_id,
                    payload.properties.block.part_id,
                    block_kind(&payload.properties.block.content),
                ));
                Ok(())
            },
        ))
        .unwrap();
    }
    {
        let sink = Arc::clone(&seen);
        ctx.on(Listener::<LlmChunkReceivedEvent>::sync(
            move |_, payload| {
                let mut seen = sink.lock().unwrap();
                seen.timeline.push("chunk");
                seen.chunk_messages.push(payload.properties.message_id);
                seen.chunks
                    .push((payload.properties.part_id, payload.properties.field));
                Ok(())
            },
        ))
        .unwrap();
    }
    seen
}

/// 只记录工具内容块里的调用标识，按发布顺序。
fn listen_tool_call_ids(ctx: &cordis_plugin_sdk::PluginRunContext) -> Arc<Mutex<Vec<String>>> {
    let call_ids: Arc<Mutex<Vec<String>>> = Arc::default();
    let sink = Arc::clone(&call_ids);
    ctx.on(Listener::<LlmBlockReceivedEvent>::sync(
        move |_, payload| {
            if let LlmBlockContent::Tool { call_id, .. } = payload.properties.block.content {
                sink.lock().unwrap().push(call_id);
            }
            Ok(())
        },
    ))
    .unwrap();
    call_ids
}

/// 响应开始时先发布回复开始事件，这条回复的内容块事件都归到同一个消息标识上；成功结束时
/// 发布一条结果为完成的结束事件。
///
/// 本次运行没有指定模型：`model_id` 取模型服务实际解析到的模型，`provider_id` 和 `mode` 为空。
#[tokio::test]
async fn response_start_announces_the_assistant_message_once() {
    let (seen, report) = run_with_listeners(text_stream, listen).await;
    assert_eq!(report.outcome, LoopOutcome::Completed);

    assert_eq!(
        seen.started,
        [(
            MESSAGE_ID.to_owned(),
            String::new(),
            "model".to_owned(),
            String::new(),
        )]
    );
    assert_eq!(seen.outcomes(), [(MESSAGE_ID, "Completed")]);
    assert_eq!(
        seen.blocks_of("prt_0"),
        [("prt_0", "Text"), ("prt_0", "Text")]
    );
}

/// 本次运行指定了模型和模式时，回复开始事件原样带出它们。
#[tokio::test]
async fn assistant_message_start_carries_the_configured_model_and_mode() {
    let mut configured = limited(turn_cap());
    let agent_context = Arc::make_mut(&mut configured.agent_context);
    agent_context.presenter.model = Some(ModelRef {
        provider: "first".into(),
        model: "model-a".into(),
        ..Default::default()
    });
    agent_context.mode = Some("plan".into());
    let (seen, report) = run_input_with_listeners(text_stream, configured, listen).await;
    assert_eq!(report.outcome, LoopOutcome::Completed);

    assert_eq!(
        seen.started,
        [(
            MESSAGE_ID.to_owned(),
            "first".to_owned(),
            "model-a".to_owned(),
            "plan".to_owned(),
        )]
    );
}

/// 自动重试的每次尝试是一条新的回复：各发布一次开始事件，被取代的那次以被放弃结束，内容块
/// 归到各自的消息标识上。
#[tokio::test]
async fn each_retry_attempt_announces_its_own_assistant_message() {
    fn retried_stream() -> Vec<Chunk> {
        vec![
            start_as(1, "attempt-1"),
            Chunk::BlockStart {
                block_index: 0,
                r#type: model_access_contracts::inference::ContentBlockType::Text,
            },
            Chunk::BlockCompleted {
                block_index: 0,
                block: ContentBlock::Text {
                    text: "partial".into(),
                    citations: None,
                    cache_control: None,
                },
            },
            start_as(2, "attempt-2"),
            Chunk::BlockStart {
                block_index: 0,
                r#type: model_access_contracts::inference::ContentBlockType::Text,
            },
            Chunk::BlockCompleted {
                block_index: 0,
                block: ContentBlock::Text {
                    text: "done".into(),
                    citations: None,
                    cache_control: None,
                },
            },
            loop_services::reply(
                vec![ContentBlock::Text {
                    text: "done".into(),
                    citations: None,
                    cache_control: None,
                }],
                1,
            ),
        ]
    }
    let (seen, report) = run_with_listeners(retried_stream, listen).await;
    assert_eq!(report.outcome, LoopOutcome::Completed);

    let started: Vec<&str> = seen.started.iter().map(|entry| entry.0.as_str()).collect();
    assert_eq!(started, ["attempt-1", "attempt-2"]);
    // 每次尝试的正文块各有一条空状态和一条完成状态。
    let blocks: Vec<(&str, &str)> = seen
        .blocks
        .iter()
        .map(|(message_id, ..)| (message_id.as_str(), "Text"))
        .collect();
    assert_eq!(
        blocks,
        [
            ("attempt-1", "Text"),
            ("attempt-1", "Text"),
            ("attempt-2", "Text"),
            ("attempt-2", "Text")
        ]
    );
    assert_eq!(
        seen.outcomes(),
        [("attempt-1", "Abandoned"), ("attempt-2", "Completed")]
    );
}

/// 一个只有增量、没有完整内容块的尝试被重试取代时，先给这次尝试发布被放弃的结束事件，再
/// 发布新尝试的开始事件；被放弃的原因是它被重试取代。
#[tokio::test]
async fn a_retried_attempt_ends_as_abandoned() {
    fn partial_then_retried_stream() -> Vec<Chunk> {
        vec![
            start_as(1, "attempt-1"),
            Chunk::BlockStart {
                block_index: 0,
                r#type: model_access_contracts::inference::ContentBlockType::Text,
            },
            Chunk::TextDelta {
                block_index: 0,
                text: "partial".into(),
            },
            start_as(2, "attempt-2"),
            Chunk::BlockCompleted {
                block_index: 0,
                block: ContentBlock::Text {
                    text: "done".into(),
                    citations: None,
                    cache_control: None,
                },
            },
            loop_services::reply(
                vec![ContentBlock::Text {
                    text: "done".into(),
                    citations: None,
                    cache_control: None,
                }],
                1,
            ),
        ]
    }
    let (seen, report) = run_with_listeners(partial_then_retried_stream, listen).await;
    assert_eq!(report.outcome, LoopOutcome::Completed);

    assert_eq!(
        seen.outcomes(),
        [("attempt-1", "Abandoned"), ("attempt-2", "Completed")]
    );
    assert_eq!(seen.completed[0].2, "model attempt was replaced by a retry");
}

/// 模型流出错时这次运行以失败结束，认定过的回复以失败收尾，原因取模型失败的公开代码；
/// 已经有完整内容块的尝试同样收尾；成功结束的回复不产生失败事件。
#[tokio::test]
async fn a_failed_attempt_ends_as_failed() {
    fn failed_stream() -> Vec<Chunk> {
        vec![
            start(1),
            Chunk::TextDelta {
                block_index: 0,
                text: "partial".into(),
            },
            Chunk::Finish(Err(ErrorCategory::Internal.into())),
        ]
    }
    let (seen, report) = run_with_listeners(failed_stream, listen).await;
    assert_ne!(report.outcome, LoopOutcome::Completed);

    assert_eq!(seen.outcomes(), [(MESSAGE_ID, "Failed")]);
    assert!(!seen.completed[0].2.is_empty(), "{:?}", seen.completed);

    // 已有完整内容块的尝试同样以失败收尾。
    fn failed_after_a_block() -> Vec<Chunk> {
        vec![
            start(1),
            Chunk::BlockStart {
                block_index: 0,
                r#type: model_access_contracts::inference::ContentBlockType::Text,
            },
            Chunk::BlockCompleted {
                block_index: 0,
                block: ContentBlock::Text {
                    text: "partial".into(),
                    citations: None,
                    cache_control: None,
                },
            },
            Chunk::Finish(Err(ErrorCategory::Internal.into())),
        ]
    }
    let (seen, _) = run_with_listeners(failed_after_a_block, listen).await;
    assert_eq!(seen.outcomes(), [(MESSAGE_ID, "Failed")]);
    assert!(!seen.completed[0].2.is_empty(), "{:?}", seen.completed);
}

/// 用给定的模型流构造测试模型；每次请求都给出同一串分片。
fn model_with(chunks: fn() -> Vec<Chunk>) -> impl LlmRuntimeApi + 'static {
    TestModel(move |_: Option<PrepareCallOptions>| {
        Ok(prepared(move |_: AdapterCall| {
            futures_util::stream::iter(chunks()).boxed()
        }))
    })
}

/// 用给定的模型流跑完一次 Run，返回监听器记录的事件。
///
/// 测试模型对每次请求都返回同一串分片；流里带工具调用时运行会开启下一轮，
/// 所以这里限制最多两轮，避免运行无限续推。
async fn run_with(chunks: fn() -> Vec<Chunk>) -> (Seen, LoopReport) {
    run_with_listeners(chunks, listen).await
}

/// 用给定的模型流和监听器装配方式跑完一次 Run，返回监听器记录的事件。
///
/// `install` 在宿主上下文上登记监听器，返回它们写入的事件记录。
async fn run_with_listeners<T: Clone>(
    chunks: fn() -> Vec<Chunk>,
    install: impl FnOnce(&cordis_plugin_sdk::PluginRunContext) -> Arc<Mutex<T>>,
) -> (T, LoopReport) {
    run_input_with_listeners(chunks, limited(turn_cap()), install).await
}

/// 这些测试里的模型每次都要求调用工具，用轮数上限让运行在第二轮之后停下。
fn turn_cap() -> LoopLimits {
    LoopLimits {
        max_turns: Some(2),
        ..LoopLimits::default()
    }
}

/// 用给定的模型流、运行输入和监听器装配方式跑完一次 Run，返回监听器记录的事件。
async fn run_input_with_listeners<T: Clone>(
    chunks: fn() -> Vec<Chunk>,
    input: LoopInput,
    install: impl FnOnce(&cordis_plugin_sdk::PluginRunContext) -> Arc<Mutex<T>>,
) -> (T, LoopReport) {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    publish_model(&runtime, model_with(chunks)).await;
    publish_session_backed_context(&runtime).await;
    let (ctx, _fiber) = loop_context(
        &runtime,
        InjectSpec::none()
            .require::<LlmRuntimeService>()
            .require::<ContextService>()
            .require::<SessionService>(),
    )
    .await;
    let seen = install(&ctx);

    let report = LoopEngine::new()
        .with_plugin_ctx(ctx)
        .create(input)
        .unwrap()
        .run()
        .await;

    let recorded: T = (*seen.lock().unwrap()).clone();
    (recorded, report)
}

#[tokio::test]
async fn display_hook_is_awaited_before_each_delta_without_rewriting_the_source() {
    use agent_runtime_contracts::services::execution_and_scheduling::events::MessageDisplayWaterfall;

    let (chunks, report) = run_with_listeners(text_stream, |ctx| {
        ctx.on(Listener::<MessageDisplayWaterfall>::around(
            |_, input, _| {
                Box::pin(async move {
                    tokio::task::yield_now().await;
                    Ok(Some(input.delta.to_uppercase()))
                })
            },
        ))
        .unwrap();
        let chunks = Arc::new(Mutex::new(Vec::new()));
        let sink = chunks.clone();
        ctx.on(Listener::<LlmChunkReceivedEvent>::sync(move |_, event| {
            let chunk = event.properties;
            sink.lock()
                .unwrap()
                .push((chunk.chunk, chunk.display_delta));
            Ok(())
        }))
        .unwrap();
        chunks
    })
    .await;

    assert_eq!(report.outcome, LoopOutcome::Completed);
    assert_eq!(
        chunks,
        [
            ("hello ".to_owned(), Some("HELLO ".to_owned())),
            ("world".to_owned(), Some("WORLD".to_owned())),
        ]
    );
}

/// 正文块：开始时发一条文字为空的完整状态，每个增量各发一个小块事件，完成时发带完整文字的
/// 完整状态。
#[tokio::test]
async fn text_block_publishes_start_deltas_and_completion() {
    let (seen, report) = run_with(text_stream).await;
    assert_eq!(report.outcome, LoopOutcome::Completed);

    assert_eq!(
        seen.blocks_of("prt_0"),
        [("prt_0", "Text"), ("prt_0", "Text")]
    );
    assert_eq!(
        seen.chunks.len(),
        2,
        "one chunk event per delta: {:?}",
        seen.chunks
    );
    assert!(
        seen.chunks
            .iter()
            .all(|(part_id, field)| part_id == "prt_0" && *field == LlmChunkField::Text),
        "{:?}",
        seen.chunks
    );
}

/// 当前模型服务的流形状：响应开始后每个内容块整块完成到达，没有增量分片。
fn completed_only_stream() -> Vec<Chunk> {
    let text = ContentBlock::Text {
        text: "done".into(),
        citations: None,
        cache_control: None,
    };
    vec![
        start(1),
        Chunk::BlockCompleted {
            block_index: 0,
            block: text.clone(),
        },
        loop_services::reply(vec![text], 1),
    ]
}

/// 没有增量分片时，内容块只在完成时发一条带完整文字的完整状态。
#[tokio::test]
async fn a_block_that_arrives_complete_publishes_one_snapshot() {
    let (seen, report) = run_with(completed_only_stream).await;
    assert_eq!(report.outcome, LoopOutcome::Completed);

    assert_eq!(seen.blocks_of("prt_0"), [("prt_0", "Text")]);
}

/// 登记一个对四个事件都返回错误的监听器；它记下收到的事件，然后报错。
fn failing_listeners(ctx: &cordis_plugin_sdk::PluginRunContext) -> Arc<Mutex<Seen>> {
    let seen = Arc::new(Mutex::new(Seen::default()));
    {
        let sink = Arc::clone(&seen);
        ctx.on(Listener::<LlmReplyStartedEvent>::sync(move |_, payload| {
            let mut seen = sink.lock().unwrap();
            seen.timeline.push("started");
            seen.started.push((
                payload.properties.message_id,
                String::new(),
                String::new(),
                String::new(),
            ));
            Err(cordis_plugin_sdk::CallbackError::new(
                "started listener failed",
            ))
        }))
        .unwrap();
    }
    {
        let sink = Arc::clone(&seen);
        ctx.on(Listener::<LlmReplyCompletedEvent>::sync(
            move |_, payload| {
                let mut seen = sink.lock().unwrap();
                seen.timeline.push("completed");
                seen.completed.push((
                    payload.properties.message_id,
                    outcome_name(&payload.properties.outcome),
                    String::new(),
                ));
                Err(cordis_plugin_sdk::CallbackError::new(
                    "completed listener failed",
                ))
            },
        ))
        .unwrap();
    }
    {
        let sink = Arc::clone(&seen);
        ctx.on(Listener::<LlmBlockReceivedEvent>::sync(
            move |_, payload| {
                let mut seen = sink.lock().unwrap();
                seen.timeline.push("block");
                seen.blocks.push((
                    String::new(),
                    payload.properties.block.part_id,
                    block_kind(&payload.properties.block.content),
                ));
                Err(cordis_plugin_sdk::CallbackError::new(
                    "block listener failed",
                ))
            },
        ))
        .unwrap();
    }
    {
        let sink = Arc::clone(&seen);
        ctx.on(Listener::<LlmChunkReceivedEvent>::sync(
            move |_, payload| {
                let mut seen = sink.lock().unwrap();
                seen.timeline.push("chunk");
                seen.chunk_messages.push(payload.properties.message_id);
                seen.chunks
                    .push((payload.properties.part_id, payload.properties.field));
                Err(cordis_plugin_sdk::CallbackError::new(
                    "chunk listener failed",
                ))
            },
        ))
        .unwrap();
    }
    seen
}

/// 模型回复事件的监听器返回错误时，模型请求照常读完整个流，本轮结果不受影响。
#[tokio::test]
async fn failing_listeners_do_not_interrupt_the_model_request() {
    let (seen, report) = run_with_listeners(text_stream, failing_listeners).await;

    assert_eq!(report.outcome, LoopOutcome::Completed);
    assert!(report.errors.is_empty(), "监听器错误不属于 Loop 的错误");
    // 每个事件仍然送达监听器，之后的分片也照常处理。
    assert_eq!(seen.started.len(), 1, "{seen:?}");
    assert_eq!(seen.blocks.len(), 2, "{seen:?}");
    assert_eq!(seen.chunks.len(), 2, "{seen:?}");
    assert_eq!(seen.outcomes(), [(MESSAGE_ID, "Completed")]);
}

/// 一次模型回复里先是一个推理块，再是一个工具调用块。
fn reasoning_and_tool_stream() -> Vec<Chunk> {
    let thinking = ContentBlock::Thinking {
        thinking: "let me think".into(),
        signature: Some("sig".into()),
    };
    let call = tool_block("a", "first");
    vec![
        start(1),
        Chunk::BlockStart {
            block_index: 0,
            r#type: model_access_contracts::inference::ContentBlockType::Reasoning,
        },
        Chunk::ReasoningDelta {
            block_index: 0,
            delta: ReasoningDelta::Thinking {
                text: "let me ".into(),
                signature: None,
            },
        },
        Chunk::ReasoningDelta {
            block_index: 0,
            delta: ReasoningDelta::Thinking {
                text: "think".into(),
                signature: Some("sig".into()),
            },
        },
        Chunk::BlockCompleted {
            block_index: 0,
            block: thinking.clone(),
        },
        Chunk::BlockStart {
            block_index: 1,
            r#type: model_access_contracts::inference::ContentBlockType::ToolUse {
                id: Some("a".into()),
                name: Some("save_artifact".into()),
            },
        },
        Chunk::ToolCallDelta {
            block_index: 1,
            delta: ToolCallDelta {
                id: Some("a".into()),
                name: Some("tool".into()),
                partial_json: "{\"text\":".into(),
            },
        },
        Chunk::BlockCompleted {
            block_index: 1,
            block: call.clone(),
        },
        loop_services::reply(vec![thinking, call], 1),
    ]
}

/// 一轮模型回复（先推理、后工具调用）的内容块事件，按发出顺序排列的（内容块标识, 种类）。
const REASONING_AND_TOOL_BLOCKS: [(&str, &str); 3] = [
    ("prt_0", "Reasoning"),
    ("prt_0", "Reasoning"),
    ("prt_1", "Tool"),
];

/// 同一轮里的小块事件，按发出顺序排列的（内容块标识, 字段）。
const REASONING_AND_TOOL_CHUNKS: [(&str, LlmChunkField); 3] = [
    ("prt_0", LlmChunkField::Thinking),
    ("prt_0", LlmChunkField::Thinking),
    ("prt_1", LlmChunkField::ToolInput),
];

/// 推理块和工具输入的增量分别使用各自的字段名；工具调用在模型输出完成时有一条内容块事件，
/// 它带着模型给出的调用标识。
#[tokio::test]
async fn reasoning_and_tool_blocks_publish_their_own_events() {
    let (seen, report) = tokio::time::timeout(
        std::time::Duration::from_secs(30),
        run_with(reasoning_and_tool_stream),
    )
    .await
    .expect("the run must finish within the turn limit");

    // 流里带工具调用，所以每一轮之后都会续推；测试模型每次给出同一串分片。
    let turns = report.turns.len();
    assert_eq!(turns, 2, "运行应在轮数上限处停止");
    let blocks: Vec<(&str, &str)> = seen
        .blocks
        .iter()
        .map(|(_, part_id, kind)| (part_id.as_str(), *kind))
        .collect();
    let chunks: Vec<(&str, LlmChunkField)> = seen
        .chunks
        .iter()
        .map(|(part_id, field)| (part_id.as_str(), *field))
        .collect();
    for turn in blocks.chunks(REASONING_AND_TOOL_BLOCKS.len()) {
        assert_eq!(turn, REASONING_AND_TOOL_BLOCKS, "{blocks:?}");
    }
    for turn in chunks.chunks(REASONING_AND_TOOL_CHUNKS.len()) {
        assert_eq!(turn, REASONING_AND_TOOL_CHUNKS, "{chunks:?}");
    }
    let (call_ids, _) = run_with_listeners(reasoning_and_tool_stream, listen_tool_call_ids).await;
    assert_eq!(call_ids, ["a", "a"], "每个工具内容块都带模型给出的调用标识");
}

/// 适配器不发开始标记的流：两个正文块的增量直接到达。
fn stream_without_block_start() -> Vec<Chunk> {
    let first = ContentBlock::Text {
        text: "甲".into(),
        citations: None,
        cache_control: None,
    };
    let second = ContentBlock::Text {
        text: "乙".into(),
        citations: None,
        cache_control: None,
    };
    vec![
        Chunk::TextDelta {
            block_index: 0,
            text: "甲".into(),
        },
        Chunk::TextDelta {
            block_index: 1,
            text: "乙".into(),
        },
        Chunk::BlockCompleted {
            block_index: 0,
            block: first.clone(),
        },
        Chunk::BlockCompleted {
            block_index: 1,
            block: second.clone(),
        },
        loop_services::reply(vec![first, second], 1),
    ]
}

/// 没有响应开始标记时也要有一个非空的消息标识，且同一次回复的所有内容块共用：空标识会让
/// 写回会话的每个内容块各自被编号成一条消息，客户端按回复归属时就只剩第一块。
/// 块开始分片也不发时，空状态不再补发：每个块只有完成事件，起止时间相同。
#[tokio::test]
async fn blocks_without_a_start_marker_share_one_message_id() {
    let (seen, report) = run_with(stream_without_block_start).await;
    assert_eq!(report.outcome, LoopOutcome::Completed);

    assert_eq!(seen.started.len(), 1, "{:?}", seen.started);
    let message_id = &seen.started[0].0;
    assert!(!message_id.is_empty(), "{:?}", seen.started);
    assert_eq!(seen.chunk_messages, [message_id.as_str(); 2]);
    assert_eq!(seen.timeline, ["started", "chunk", "chunk", "block", "block", "completed"]);
    // 没有块开始分片：每个正文块只有一条完成状态。
    assert_eq!(seen.blocks.len(), 2, "{:?}", seen.blocks);
    assert!(
        seen.blocks.iter().all(|block| &block.0 == message_id),
        "{:?}",
        seen.blocks
    );
}
