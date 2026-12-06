//! 验证 Loop 在读取模型流时发布内容块事件：块开始的快照、增量，以及块完成的快照。

#[path = "support/loop_services.rs"]
mod loop_services;

use agent_runtime_contracts::execution_and_scheduling::*;
use agent_runtime_contracts::services::execution_and_scheduling::{LoopFactory, LoopHandle};
use agent_runtime_events::{MessagePartDeltaEvent, MessagePartUpdatedEvent};
use codeagent_plugin_agent_runtime::v2::loop_runtime::*;
use cordis_plugin_sdk::{InjectSpec, Listener, Runtime};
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
    Chunk::BlockStart(model_access_contracts::inference::BlockHeader {
        attempt_id: attempt,
        message_id: Some(MESSAGE_ID.into()),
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
        .create(input())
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
