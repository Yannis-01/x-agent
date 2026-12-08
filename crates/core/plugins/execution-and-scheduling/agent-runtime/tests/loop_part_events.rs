//! 验证 Loop 在读取模型流时发布的事件：响应开始时认定助手消息，没有完成的尝试以失败收尾，
//! 以及内容块事件的块开始快照、增量和块完成快照。

#[path = "support/loop_services.rs"]
mod loop_services;

use agent_runtime_contracts::execution_and_scheduling::*;
use agent_runtime_contracts::services::execution_and_scheduling::{LoopFactory, LoopHandle};
use agent_runtime_events::{
    AssistantMessageFailed, AssistantMessageFailedEvent, AssistantMessageStarted,
    AssistantMessageStartedEvent, MessagePartDeltaEvent, MessagePartUpdatedEvent,
};
use codeagent_plugin_agent_runtime::v2::loop_runtime::*;
use cordis_plugin_sdk::{InjectSpec, Listener, Runtime};
use core_contracts::ErrorCategory;
use core_wire::events::message::Part;
use futures_util::StreamExt;
use loop_services::{TestModel, loop_context, prepared, publish_model, tool_block};
use model_access_contracts::inference::{
    AdapterCall, Chunk, ContentBlock, LlmRuntimeApi, PrepareCallOptions, ReasoningDelta,
    ToolCallDelta,
};
use model_access_contracts::services::LlmRuntimeService;
use std::sync::{Arc, Mutex};

/// 监听器记录下来的事件：一行一个事件的简写，按发出的顺序排列。
type Seen = Arc<Mutex<Vec<String>>>;

fn input() -> LoopInput {
    LoopInput {
        runtime_id: "rt".into(),
        session_id: "s".into(),
        agent_instance_id: "a".into(),
        submission_id: "sub".into(),
        run_id: "r".into(),
        agent_context: Default::default(),
        prompt: Prompt::text("hello"),
        cancellation: Default::default(),
    }
}

/// 一段正文块的模型流：响应开始、两个增量、块完成、成功终态。
fn text_stream() -> Vec<Chunk> {
    let text = ContentBlock::Text {
        text: "hello world".into(),
        citations: None,
        cache_control: None,
    };
    vec![
        start(1),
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
    Chunk::BlockStart(model_access_contracts::inference::BlockHeader {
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

/// 订阅两个内容块事件，并把每个事件写成一行简写。
fn listen(ctx: &cordis_plugin_sdk::PluginRunContext) -> Seen {
    let seen = Seen::default();
    let updates = seen.clone();
    ctx.on::<MessagePartUpdatedEvent>(Listener::sync(
        move |_, event: core_wire::events::message::EventMessagePartUpdated| {
            let part = &event.properties.part;
            let text = match part {
                Part::TextPart(part) => format!("text:{:?}", part.text),
                Part::ReasoningPart(part) => format!("reasoning:{:?}", part.text),
                Part::ToolPart(part) => format!("tool:{}:{}", part.tool, tool_status(part.clone())),
                other => format!("{other:?}"),
            };
            updates.lock().unwrap().push(format!("updated {text}"));
            Ok(())
        },
    ))
    .unwrap();
    let deltas = seen.clone();
    ctx.on::<MessagePartDeltaEvent>(Listener::sync(
        move |_, event: core_wire::events::message::EventMessagePartDelta| {
            let properties = &event.properties;
            deltas.lock().unwrap().push(format!(
                "delta {} {} {:?}",
                properties.part_id, properties.field, properties.delta
            ));
            Ok(())
        },
    ))
    .unwrap();
    seen
}

/// 工具块当前的状态名。
fn tool_status(part: core_wire::events::message::ToolPart) -> &'static str {
    match part.state {
        core_wire::events::message::ToolState::Pending(_) => "pending",
        core_wire::events::message::ToolState::Running(_) => "running",
        core_wire::events::message::ToolState::Stalled(_) => "stalled",
        core_wire::events::message::ToolState::Completed(_) => "completed",
        core_wire::events::message::ToolState::Error(_) => "error",
    }
}

/// 订阅助手消息的开始、撤销事件和内容块快照事件，按发布顺序各写成一行简写。
fn listen_created_and_updated(ctx: &cordis_plugin_sdk::PluginRunContext) -> Seen {
    let seen = Seen::default();
    let failed = seen.clone();
    ctx.on::<AssistantMessageFailedEvent>(Listener::sync(
        move |_, event: AssistantMessageFailed| {
            failed
                .lock()
                .unwrap()
                .push(format!("failed {} {}", event.message_id, event.error));
            Ok(())
        },
    ))
    .unwrap();
    let started = seen.clone();
    ctx.on::<AssistantMessageStartedEvent>(Listener::sync(
        move |_, event: AssistantMessageStarted| {
            started.lock().unwrap().push(format!(
                "created {} {}/{} {}",
                event.message_id, event.provider_id, event.model_id, event.mode
            ));
            Ok(())
        },
    ))
    .unwrap();
    let updates = seen.clone();
    ctx.on::<MessagePartUpdatedEvent>(Listener::sync(
        move |_, event: core_wire::events::message::EventMessagePartUpdated| {
            let message_id = match &event.properties.part {
                Part::TextPart(part) => part.message_id.clone(),
                Part::ReasoningPart(part) => part.message_id.clone(),
                Part::ToolPart(part) => part.message_id.clone(),
                other => format!("{other:?}"),
            };
            updates
                .lock()
                .unwrap()
                .push(format!("updated {message_id}"));
            Ok(())
        },
    ))
    .unwrap();
    seen
}

/// 响应开始时先认定助手消息，这条回复的内容块事件都归到同一个消息标识上。
///
/// 本次运行没有指定模型：`modelID` 取模型服务实际解析到的模型，`providerID` 和 `mode` 为空。
#[tokio::test]
async fn response_start_announces_the_assistant_message_once() {
    let (seen, report) = run_with_listeners(text_stream, listen_created_and_updated).await;
    assert_eq!(report.outcome, LoopOutcome::Completed);

    assert_eq!(
        seen,
        [
            format!("created {MESSAGE_ID} /model "),
            format!("updated {MESSAGE_ID}"),
            format!("updated {MESSAGE_ID}"),
        ]
    );
}

/// 本次运行指定了模型和模式时，助手消息开始事件原样带出它们。
#[tokio::test]
async fn assistant_message_start_carries_the_configured_model_and_mode() {
    let mut configured = input();
    let agent_context = Arc::make_mut(&mut configured.agent_context);
    agent_context.model = Some(ModelRef {
        provider: "first".into(),
        model: "model-a".into(),
        ..Default::default()
    });
    agent_context.mode = Some("plan".into());
    let (seen, report) =
        run_input_with_listeners(text_stream, configured, listen_created_and_updated).await;
    assert_eq!(report.outcome, LoopOutcome::Completed);

    assert_eq!(seen[0], format!("created {MESSAGE_ID} first/model-a plan"));
}

/// 自动重试的每次尝试是一条新的助手消息：各认定一次，被取代的那次以失败收尾，内容块归到
/// 各自的消息标识上。
#[tokio::test]
async fn each_retry_attempt_announces_its_own_assistant_message() {
    fn retried_stream() -> Vec<Chunk> {
        vec![
            start_as(1, "attempt-1"),
            Chunk::BlockCompleted {
                block_index: 0,
                block: ContentBlock::Text {
                    text: "partial".into(),
                    citations: None,
                    cache_control: None,
                },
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
    let (seen, report) = run_with_listeners(retried_stream, listen_created_and_updated).await;
    assert_eq!(report.outcome, LoopOutcome::Completed);

    assert_eq!(
        seen,
        [
            "created attempt-1 /model ",
            "updated attempt-1",
            "failed attempt-1 model attempt was replaced by a retry",
            "created attempt-2 /model ",
            "updated attempt-2",
        ]
    );
}

/// 一个只有增量、没有完整内容块的尝试被重试取代时，先给它认定过的助手消息收尾，再认定新尝试的。
#[tokio::test]
async fn a_retried_attempt_ends_with_a_failure_notification() {
    fn partial_then_retried_stream() -> Vec<Chunk> {
        vec![
            start_as(1, "attempt-1"),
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
    let (seen, report) =
        run_with_listeners(partial_then_retried_stream, listen_created_and_updated).await;
    assert_eq!(report.outcome, LoopOutcome::Completed);

    assert_eq!(
        seen,
        [
            "created attempt-1 /model ",
            "updated attempt-1",
            "failed attempt-1 model attempt was replaced by a retry",
            "created attempt-2 /model ",
            "updated attempt-2",
        ]
    );
}

/// 模型流出错时这次运行以失败结束，认定过的助手消息以失败收尾，原因取模型失败的公开代码；
/// 已经有完整内容块的尝试同样收尾；成功结束的回复不产生失败通知。
#[tokio::test]
async fn a_failed_attempt_ends_with_a_failure_notification() {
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
    let (seen, report) = run_with_listeners(failed_stream, listen_created_and_updated).await;
    assert_ne!(report.outcome, LoopOutcome::Completed);

    assert_eq!(seen.len(), 3, "{seen:?}");
    assert_eq!(seen[0], format!("created {MESSAGE_ID} /model "));
    assert_eq!(seen[1], format!("updated {MESSAGE_ID}"));
    assert!(
        seen[2].starts_with(&format!("failed {MESSAGE_ID} ")),
        "{seen:?}"
    );

    // 已有完整内容块的尝试同样以失败收尾。
    fn failed_after_a_block() -> Vec<Chunk> {
        vec![
            start(1),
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
    let (seen, _) = run_with_listeners(failed_after_a_block, listen_created_and_updated).await;
    assert_eq!(seen.len(), 3, "{seen:?}");
    assert!(
        seen[2].starts_with(&format!("failed {MESSAGE_ID} ")),
        "{seen:?}"
    );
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
async fn run_with(chunks: fn() -> Vec<Chunk>) -> (Vec<String>, LoopReport) {
    run_with_listeners(chunks, listen).await
}

/// 用给定的模型流和监听器装配方式跑完一次 Run，返回监听器记录的事件。
///
/// `install` 在宿主上下文上登记监听器，返回它们写入的事件记录。
async fn run_with_listeners(
    chunks: fn() -> Vec<Chunk>,
    install: impl FnOnce(&cordis_plugin_sdk::PluginRunContext) -> Seen,
) -> (Vec<String>, LoopReport) {
    run_input_with_listeners(chunks, input(), install).await
}

/// 用给定的模型流、运行输入和监听器装配方式跑完一次 Run，返回监听器记录的事件。
async fn run_input_with_listeners(
    chunks: fn() -> Vec<Chunk>,
    input: LoopInput,
    install: impl FnOnce(&cordis_plugin_sdk::PluginRunContext) -> Seen,
) -> (Vec<String>, LoopReport) {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    publish_model(&runtime, model_with(chunks)).await;
    let (ctx, _fiber) =
        loop_context(&runtime, InjectSpec::none().require::<LlmRuntimeService>()).await;
    let seen = install(&ctx);

    let report = LoopEngine::new()
        .with_limits(LoopLimits {
            max_turns: Some(2),
            ..LoopLimits::default()
        })
        .with_plugin_ctx(ctx)
        .create(input)
        .unwrap()
        .run()
        .await;

    (seen.lock().unwrap().clone(), report)
}

/// 正文块：开始时发一条空快照，每个增量各发一个增量事件，完成时发带完整文字的快照。
#[tokio::test]
async fn text_block_publishes_start_deltas_and_completion() {
    let (seen, report) = run_with(text_stream).await;
    assert_eq!(report.outcome, LoopOutcome::Completed);

    assert_eq!(
        seen,
        [
            "updated text:\"\"",
            "delta prt_0 text \"hello \"",
            "delta prt_0 text \"world\"",
            "updated text:\"hello world\"",
        ]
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

/// 没有增量分片时，内容块只在完成时发一条带完整文字的快照。
#[tokio::test]
async fn a_block_that_arrives_complete_publishes_one_snapshot() {
    let (seen, report) = run_with(completed_only_stream).await;
    assert_eq!(report.outcome, LoopOutcome::Completed);

    assert_eq!(seen, ["updated text:\"done\""]);
}

/// 登记一个对两个事件都返回错误的监听器；它记下收到的事件，然后报错。
fn failing_listeners(ctx: &cordis_plugin_sdk::PluginRunContext) -> Seen {
    let seen = Seen::default();
    let updates = seen.clone();
    ctx.on::<MessagePartUpdatedEvent>(Listener::sync(
        move |_, event: core_wire::events::message::EventMessagePartUpdated| {
            updates
                .lock()
                .unwrap()
                .push(format!("updated {:?}", event.id));
            Err(cordis_plugin_sdk::CallbackError::new(
                "updated listener failed",
            ))
        },
    ))
    .unwrap();
    let deltas = seen.clone();
    ctx.on::<MessagePartDeltaEvent>(Listener::sync(
        move |_, event: core_wire::events::message::EventMessagePartDelta| {
            deltas.lock().unwrap().push(format!("delta {:?}", event.id));
            Err(cordis_plugin_sdk::CallbackError::new(
                "delta listener failed",
            ))
        },
    ))
    .unwrap();
    seen
}

/// 内容块事件的监听器返回错误时，模型请求照常读完整个流，本轮结果不受影响。
#[tokio::test]
async fn failing_listeners_do_not_interrupt_the_model_request() {
    let (seen, report) = run_with_listeners(text_stream, failing_listeners).await;

    assert_eq!(report.outcome, LoopOutcome::Completed);
    assert!(report.errors.is_empty(), "监听器错误不属于 Loop 的错误");
    // 每个事件仍然送达监听器，之后的分片也照常处理。
    assert_eq!(seen.len(), 4);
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

/// 一轮模型回复（先推理、后工具调用）产生的事件，按发出顺序排列。工具调用在执行结束后
/// 再发布一条终态；这个运行里没有工具运行时，所以工具被拒绝，终态为出错。
const REASONING_AND_TOOL_TURN: [&str; 7] = [
    "updated reasoning:\"\"",
    "delta prt_0 thinking \"let me \"",
    "delta prt_0 thinking \"think\"",
    "updated reasoning:\"let me think\"",
    "delta prt_1 tool_input \"{\\\"text\\\":\"",
    "updated tool:save_artifact:running",
    "updated tool:save_artifact:error",
];

/// 推理块和工具输入的增量分别使用各自的字段名；工具块在模型输出完成时状态为运行中，执行结束后带终态。
#[tokio::test(start_paused = true)]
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
    assert_eq!(seen.len(), REASONING_AND_TOOL_TURN.len() * turns);
    for turn in seen.chunks(REASONING_AND_TOOL_TURN.len()) {
        assert_eq!(turn, REASONING_AND_TOOL_TURN);
    }
}

/// 适配器不发响应开始标记的流：两个正文块的增量直接到达，没有 `BlockStart`。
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
#[tokio::test]
async fn blocks_without_a_start_marker_share_one_message_id() {
    let (ids, report) = run_with_listeners(stream_without_block_start, |ctx| {
        let ids = Seen::default();
        let sink = ids.clone();
        ctx.on::<MessagePartDeltaEvent>(Listener::sync(
            move |_, event: core_wire::events::message::EventMessagePartDelta| {
                sink.lock()
                    .unwrap()
                    .push(event.properties.message_id.clone());
                Ok(())
            },
        ))
        .unwrap();
        ids
    })
    .await;

    assert_eq!(report.outcome, LoopOutcome::Completed);
    assert!(ids.len() >= 2, "{ids:?}");
    assert!(ids.iter().all(|id| !id.is_empty()), "{ids:?}");
    assert!(ids.windows(2).all(|pair| pair[0] == pair[1]), "{ids:?}");
}
