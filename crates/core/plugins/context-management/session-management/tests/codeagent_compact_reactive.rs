//! compact-reactive 的 Cordis 适配：超限续推询问触发响应式压缩、仅响应式模式接管手动压缩。
//!
// 上游 413 要经模型侧归类为上下文超限（`ContextLimitExceeded`）才会到达这里；不带超限错误码的
// 413 目前被归为 `RequestPayloadTooLarge`，不会触发响应式压缩，由模型侧补齐识别。

mod support;

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use agent_runtime_contracts::execution_and_scheduling::{
    Continuation, ErrorPhase, LoopError, LoopErrorReason, LoopOutcome, RunId, TurnSummary,
};
use agent_runtime_contracts::execution_and_scheduling::{Phase, PhaseResult};
use codeagent_plugin_session_management::codeagent::context_persist::PERSISTED_OUTPUT_PREFIX;
use codeagent_plugin_session_management::codeagent::event_envelope::envelope_for;
use codeagent_plugin_session_management::codeagent::session_media::session_media::SessionMedia;
use codeagent_plugin_session_management::plugin::codeagent::compact_reactive::CompactReactivePlugin;
use context_management_contracts::BoxFuture;
use context_management_contracts::ToolCallId;
use context_management_contracts::session::Message;
use context_management_contracts::session::MessageRevision;
use context_management_contracts::session::{
    ConversationMessage, ConversationMessageExt, MessageBlock,
};
use context_management_contracts::session::{MessageExt, MessageId};
use context_management_contracts::session_management::compact::{
    CompactApi, CompactDirection, CompactEngine, CompactError, CompactManualRequestedArgs,
    CompactManualRequestedDecision, CompactRequest, CompactTrigger, CompactionCommitted,
    CompactionDelta, CompactionEndReason, CompactionEnded, CompactionFailure, CompactionStarted,
};
use context_management_contracts::session_management::service::compact::{
    CompactManualRequestedEvent, CompactService, CompactionDeltaEvent, CompactionEndedEvent,
    CompactionStartedEvent,
};
use cordis_plugin_sdk::sdk::FunctionPlugin;
use cordis_plugin_sdk::{
    Context, Listener, ListenerOptions, PluginRunContext, ResourceError, Runtime,
};
use core_contracts::{SessionId, TurnId};
use support::window_model::mount_window_model;

use agent_runtime_contracts::services::execution_and_scheduling::events::{
    LoopContinuationWaterfall, LoopStageEvent,
};
use agent_runtime_contracts::services::execution_and_scheduling::loop_events::LoopContinuationInput;
use agent_runtime_contracts::services::execution_and_scheduling::{
    LoopStage, LoopStageNotification,
};
use context_management_contracts::session::service::{SessionClosedEvent, SessionMediaService};
use context_management_contracts::session::{SessionCloseReason, SessionClosedPayload};

/// 会话标识：会话媒体要求标识形如 UUID，否则落盘会被拒绝。
const SESSION: &str = "33333333-3333-4333-8333-333333333333";
const RETRY_SOURCE: &str = "compact-reactive";
const RETRY_REASON: &str = "reactive_compact_retry";
const FALLBACK_REASON: &str = "reactive_compact_fallback";
const ERROR_MARKER: &str = "SECRET-ERROR-MARKER-7f3a";
const SUMMARY_MARKER: &str = "SECRET-SUMMARY-MARKER-91c0";

fn continuation(is_continue: bool, source: &str, reason: &str) -> Continuation {
    Continuation {
        is_continue,
        source: source.to_owned(),
        reason: reason.to_owned(),
        input: None,
    }
}

fn downstream() -> Continuation {
    continuation(false, "test", "chain_end")
}

fn retry() -> Continuation {
    continuation(true, RETRY_SOURCE, RETRY_REASON)
}

fn fallback() -> Continuation {
    continuation(true, RETRY_SOURCE, FALLBACK_REASON)
}

/// 压缩写入的摘要消息：带 `isCompactSummary` 标记的 user 消息。
fn summary_message(text: &str) -> Message {
    let mut body = ConversationMessage::new(vec![MessageBlock::Text {
        text: text.to_owned(),
    }]);
    body.head
        .meta
        .insert("isCompactSummary".to_owned(), serde_json::Value::Bool(true));
    Message::User(body)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FakeResult {
    /// 压缩提交，当前轮以前的历史被一条摘要替换。
    Success,
    /// 压缩提交，但当前轮以前的历史被换成同样多的摘要：会话没有变小。
    NoShrink,
    Aborted,
    Failed,
}

/// 模拟压缩主流程按范围提交：只替换 `message_id` 这条消息之前的内容，当前轮原样保留。
/// 范围里没有消息时与引擎一样以失败结束；失败与中止不改会话。
fn commit(
    session: &support::FakeSession,
    result: FakeResult,
    request: &CompactRequest,
) -> Result<(), CompactionFailure> {
    let mut messages = session.messages_snapshot();
    let pivot = request
        .message_id
        .as_ref()
        .and_then(|id| messages.iter().position(|message| &message.head().id == id));
    let failed = || CompactionFailure::Failed {
        error: ERROR_MARKER.to_owned(),
        operation_id: request.operation_id.clone(),
    };
    match (result, pivot) {
        (FakeResult::Aborted, _) => Err(CompactionFailure::Aborted {
            operation_id: request.operation_id.clone(),
        }),
        (FakeResult::Failed, _) | (_, None | Some(0)) => Err(failed()),
        (FakeResult::Success, Some(pivot)) => {
            messages.splice(..pivot, [summary_message(SUMMARY_MARKER)]);
            session.set_messages(messages);
            Ok(())
        }
        (FakeResult::NoShrink, Some(pivot)) => {
            messages.splice(..pivot, [summary_message("a"), summary_message("b")]);
            session.set_messages(messages);
            Ok(())
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct RequestRecord {
    /// `true` 表示经 `request_compaction`（提交），`false` 表示经 `generate_summary`（只生成）。
    committed: bool,
    trigger: CompactTrigger,
    model: String,
    instructions: Option<String>,
    direction: Option<CompactDirection>,
    message_id: Option<MessageId>,
    /// 请求发起时已经落盘的工具结果条数。
    persisted_results: usize,
}

#[derive(Clone)]
struct FakeCompact {
    requests: Arc<Mutex<Vec<RequestRecord>>>,
    result: Arc<Mutex<FakeResult>>,
    gate: Arc<Mutex<Option<tokio::sync::oneshot::Receiver<()>>>>,
    /// 压缩提交后改写的会话。
    session: support::FakeSession,
}

impl FakeCompact {
    fn requests(&self) -> Vec<RequestRecord> {
        self.requests.lock().unwrap().clone()
    }

    fn record(&self, request: &CompactRequest, committed: bool) {
        self.requests.lock().unwrap().push(RequestRecord {
            committed,
            trigger: request.trigger,
            model: request.model.model_id.clone(),
            instructions: request.custom_instructions.clone(),
            direction: request.direction,
            message_id: request.message_id.clone(),
            persisted_results: persisted_results(&self.session.messages_snapshot()),
        });
    }

    fn committed(&self, operation_id: &str) -> Result<CompactionCommitted, CompactionFailure> {
        match *self.result.lock().unwrap() {
            FakeResult::Success | FakeResult::NoShrink => Ok(CompactionCommitted {
                revision: MessageRevision {
                    revision_id: "2".to_owned(),
                },
                operation_id: operation_id.to_owned(),
                summary_text: SUMMARY_MARKER.to_owned(),
                trigger: CompactTrigger::Reactive,
                pre_tokens: 0,
                messages_summarized: 2,
                preserved_segment: false,
            }),
            FakeResult::Aborted => Err(CompactionFailure::Aborted {
                operation_id: operation_id.to_owned(),
            }),
            FakeResult::Failed => Err(CompactionFailure::Failed {
                error: ERROR_MARKER.to_owned(),
                operation_id: operation_id.to_owned(),
            }),
        }
    }

    fn summary(&self) -> Result<String, CompactError> {
        match *self.result.lock().unwrap() {
            FakeResult::Success | FakeResult::NoShrink => Ok(SUMMARY_MARKER.to_owned()),
            FakeResult::Aborted => Err(CompactError::Aborted),
            FakeResult::Failed => Err(CompactError::Engine(ERROR_MARKER.to_owned())),
        }
    }
}

impl CompactApi for FakeCompact {
    fn request_compaction<'a>(
        &'a self,
        _session_id: &'a SessionId,
        request: CompactRequest,
    ) -> BoxFuture<'a, Result<CompactionCommitted, CompactionFailure>> {
        self.record(&request, true);
        let outcome = self.committed(&request.operation_id);
        let gate = self.gate.lock().unwrap().take();
        let session = self.session.clone();
        let result = *self.result.lock().unwrap();
        Box::pin(async move {
            if let Some(gate) = gate {
                let _ = gate.await;
            }
            match commit(&session, result, &request) {
                Ok(()) => outcome,
                Err(error) => Err(error),
            }
        })
    }

    fn generate_summary<'a>(
        &'a self,
        _session_id: &'a SessionId,
        request: CompactRequest,
    ) -> BoxFuture<'a, Result<String, CompactError>> {
        self.record(&request, false);
        let summary = self.summary();
        Box::pin(async move { summary })
    }

    fn register_engine(&self, _engine: Box<dyn CompactEngine>) -> Result<(), CompactError> {
        Ok(())
    }
}

fn messages(count: usize) -> Vec<Message> {
    let mut messages = Vec::new();
    for index in 0..count {
        messages.push(support::user_message(
            &format!("m{index}"),
            &format!("message {index}"),
        ));
    }
    messages
}

/// 一条带工具调用与结果的 assistant 消息；`units` 是结果文本的长度。
fn tool_message(id: &str, units: usize) -> Message {
    let mut body = ConversationMessage::new(vec![
        MessageBlock::ToolUse {
            id: ToolCallId::new(id.to_owned()),
            name: "Bash".to_owned(),
            input: serde_json::json!({ "command": "ls" }),
        },
        MessageBlock::ToolResult {
            tool_use_id: ToolCallId::new(id.to_owned()),
            content: serde_json::Value::String("x".repeat(units)),
            is_error: false,
        },
    ]);
    body.head.id = MessageId(id.to_owned());
    Message::Assistant(body)
}

/// 明显长于落盘引用的工具结果长度。
const LONG_RESULT: usize = 6_000_usize;
/// 预估约 10 万 token 的结果：超过一次裁剪的下限预算（5 万 token），一次只裁一条。
const HUGE_RESULT: usize = 400_000_usize;

/// 带图片的结果：块数组里先有一条文本，再是一张 base64 图片。
fn image_message(id: &str) -> Message {
    let tool_use_id = ToolCallId::new(id.to_owned());
    let mut body = ConversationMessage::new(vec![
        MessageBlock::ToolUse {
            id: tool_use_id.clone(),
            name: "Screenshot".to_owned(),
            input: serde_json::json!({}),
        },
        MessageBlock::ToolResult {
            tool_use_id,
            content: serde_json::json!([
                { "type": "text", "text": "screenshot taken" },
                { "type": "image", "source": { "type": "base64", "media_type": "image/png", "data": "iVBORw0KGgo=" } }
            ]),
            is_error: false,
        },
    ]);
    body.head.id = MessageId(id.to_owned());
    Message::Assistant(body)
}

/// `[u0, 图片结果, u1, t2, t3]`：当前轮以前有一条图片结果，当前轮里有两组文本结果。
fn image_messages() -> Vec<Message> {
    vec![
        support::user_message("u0", "第一问"),
        image_message("t0"),
        support::user_message("u1", "第二问"),
        tool_message("t2", LONG_RESULT),
        tool_message("t3", LONG_RESULT),
    ]
}

/// 与 [`tool_messages`] 布局相同，但每条结果都远超一次裁剪的预算。
fn huge_tool_messages() -> Vec<Message> {
    tool_messages()
        .into_iter()
        .map(|message| match message.blocks().get(1) {
            Some(MessageBlock::ToolResult { tool_use_id, .. }) => {
                tool_message(tool_use_id.as_str(), HUGE_RESULT)
            }
            _ => message,
        })
        .collect()
}

/// `[u0, t0, t1, u1, t2, t3, t4, t5]`：两组工具结果在当前轮以前，四组在当前轮里。
fn tool_messages() -> Vec<Message> {
    let mut messages = vec![
        support::user_message("u0", "第一问"),
        tool_message("t0", LONG_RESULT),
        tool_message("t1", LONG_RESULT),
        support::user_message("u1", "第二问"),
    ];
    messages.extend(["t2", "t3", "t4", "t5"].map(|id| tool_message(id, LONG_RESULT)));
    messages
}

fn tool_results(messages: &[Message]) -> Vec<String> {
    messages
        .iter()
        .flat_map(|message| message.blocks().iter())
        .filter_map(|block| match block {
            MessageBlock::ToolResult { content, .. } => content.as_str(),
            _ => None,
        })
        .map(ToOwned::to_owned)
        .collect()
}

fn persisted_results(messages: &[Message]) -> usize {
    tool_results(messages)
        .iter()
        .filter(|text| text.starts_with(PERSISTED_OUTPUT_PREFIX))
        .count()
}

/// 各条含工具结果的消息里的文本结果是否已落盘，按消息顺序；图片结果不计入。
fn persisted_flags(session: &support::FakeSession) -> Vec<bool> {
    session
        .messages_snapshot()
        .iter()
        .filter(|message| {
            message
                .blocks()
                .iter()
                .any(|block| matches!(block, MessageBlock::ToolResult { .. }))
        })
        .map(|message| persisted_results(std::slice::from_ref(message)) > 0)
        .collect()
}

fn message_ids(messages: &[Message]) -> Vec<String> {
    messages
        .iter()
        .map(|message| message.head().id.0.clone())
        .collect()
}

struct Harness {
    _runtime: Runtime,
    root: Context,
    session: support::FakeSession,
    compact: FakeCompact,
    started: Arc<Mutex<Vec<CompactionStarted>>>,
    deltas: Arc<Mutex<Vec<CompactionDelta>>>,
    ended: Arc<Mutex<Vec<CompactionEnded>>>,
}

async fn harness(message_count: usize, result: FakeResult, with_model: bool) -> Harness {
    mount(messages(message_count), result, with_model, false).await
}

/// 带工具结果与真实会话媒体服务的夹具：超限恢复可以把工具结果落盘。
async fn tool_harness(result: FakeResult) -> Harness {
    mount(tool_messages(), result, true, true).await
}

async fn mount(
    messages: Vec<Message>,
    result: FakeResult,
    with_model: bool,
    with_media: bool,
) -> Harness {
    let (runtime, root) = support::runtime();
    let session = support::FakeSession::new();
    let session_id = SessionId::from(SESSION);
    session.register(&session_id);
    session.set_messages(messages);
    root.plugin(support::FakeSessionPlugin, Arc::new(session.clone()))
        .await
        .unwrap();
    if with_media {
        mount_media(&root).await;
    }
    if with_model {
        mount_window_model(&root, 200_000).await;
    }
    let compact = mount_compact(&root, result, session.clone()).await;
    let started = mount_started_listener(&root).await;
    let deltas = mount_delta_listener(&root).await;
    let ended = mount_ended_listener(&root).await;
    root.plugin(CompactReactivePlugin, ()).await.unwrap();
    Harness {
        _runtime: runtime,
        root,
        session,
        compact,
        started,
        deltas,
        ended,
    }
}

async fn mount_compact(
    root: &Context,
    result: FakeResult,
    session: support::FakeSession,
) -> FakeCompact {
    let compact = FakeCompact {
        requests: Arc::default(),
        result: Arc::new(Mutex::new(result)),
        gate: Arc::default(),
        session,
    };
    let captured = Arc::new(compact.clone());
    root.plugin(
        FunctionPlugin::new("test.compact", move |run: PluginRunContext, _: Arc<()>| {
            let captured = (*captured).clone();
            async move {
                run.provide(Arc::new(CompactService {
                    api: Box::new(captured),
                }))?;
                Ok::<_, ResourceError>(())
            }
        }),
        (),
    )
    .await
    .unwrap();
    compact
}

/// 挂载落在临时目录上的真实会话媒体服务；目录保留到进程结束。
async fn mount_media(root: &Context) {
    let tempdir = tempfile::tempdir().expect("config home");
    let home = tempdir.path().to_path_buf();
    std::mem::forget(tempdir);
    std::fs::create_dir_all(home.join("projects").join("project").join(SESSION))
        .expect("session directory");
    let media = Arc::new(SessionMediaService {
        api: Box::new(SessionMedia::new(home).expect("session media")),
    });
    root.plugin(
        FunctionPlugin::new(
            "test.session-media",
            move |run: PluginRunContext, _: Arc<()>| {
                let media = media.clone();
                async move {
                    run.provide(media)?;
                    Ok::<_, ResourceError>(())
                }
            },
        ),
        (),
    )
    .await
    .unwrap();
}

async fn mount_started_listener(root: &Context) -> Arc<Mutex<Vec<CompactionStarted>>> {
    let started = Arc::new(Mutex::new(Vec::new()));
    let captured = Arc::clone(&started);
    root.plugin(
        FunctionPlugin::new(
            "test.compaction-started",
            move |run: PluginRunContext, _: Arc<()>| {
                let captured = Arc::clone(&captured);
                async move {
                    run.on(
                        Listener::<CompactionStartedEvent>::observer(move |_, args| {
                            captured.lock().unwrap().push(args.properties);
                            async { Ok(()) }
                        })
                        .options(ListenerOptions::global()),
                    )?;
                    Ok::<_, ResourceError>(())
                }
            },
        ),
        (),
    )
    .await
    .unwrap();
    started
}

async fn mount_delta_listener(root: &Context) -> Arc<Mutex<Vec<CompactionDelta>>> {
    let deltas = Arc::new(Mutex::new(Vec::new()));
    let captured = Arc::clone(&deltas);
    root.plugin(
        FunctionPlugin::new(
            "test.compaction-delta",
            move |run: PluginRunContext, _: Arc<()>| {
                let captured = Arc::clone(&captured);
                async move {
                    run.on(Listener::<CompactionDeltaEvent>::observer(move |_, args| {
                        captured.lock().unwrap().push(args.properties);
                        async { Ok(()) }
                    })
                    .options(ListenerOptions::global()))?;
                    Ok::<_, ResourceError>(())
                }
            },
        ),
        (),
    )
    .await
    .unwrap();
    deltas
}

async fn mount_ended_listener(root: &Context) -> Arc<Mutex<Vec<CompactionEnded>>> {
    let ended = Arc::new(Mutex::new(Vec::new()));
    let captured = Arc::clone(&ended);
    root.plugin(
        FunctionPlugin::new(
            "test.compaction-ended",
            move |run: PluginRunContext, _: Arc<()>| {
                let captured = Arc::clone(&captured);
                async move {
                    run.on(Listener::<CompactionEndedEvent>::observer(move |_, args| {
                        captured.lock().unwrap().push(args.properties);
                        async { Ok(()) }
                    })
                    .options(ListenerOptions::global()))?;
                    Ok::<_, ResourceError>(())
                }
            },
        ),
        (),
    )
    .await
    .unwrap();
    ended
}

/// 构造一次续推询问：`reason` 为 `Some` 时本轮带该错误原因。
fn ask(turn: &str, reason: Option<LoopErrorReason>) -> LoopContinuationInput {
    LoopContinuationInput {
        session_id: SessionId::from(SESSION),
        run_id: RunId::new("r"),
        turn: TurnSummary {
            turn_id: TurnId::new(turn),
            ..TurnSummary::default()
        },
        turn_count: 1,
        tool_call_count: 0,
        error: reason.map(|reason| LoopError {
            turn_id: Some(TurnId::new(turn)),
            phase: ErrorPhase::ModelRequest,
            reason,
            message: "model request failed".to_owned(),
            retryable: false,
        }),
    }
}

async fn run_ask(root: &Context, downstream: Continuation) -> Continuation {
    let input = ask("t1", Some(LoopErrorReason::ContextLimitExceeded));
    let downstream = Arc::new(std::sync::Mutex::new(downstream));
    root.waterfall::<LoopContinuationWaterfall, _, _>(input, move |_| {
        let downstream = downstream.lock().unwrap().clone();
        async move { Ok(downstream) }
    })
    .await
    .unwrap()
}

/// 按运行时 `emit_stage` 的形状发布一条轮次阶段通知：`Finalized` 带当前轮次标识，`LoopEnd`
/// 不带轮次标识。
fn emit_stage(root: &Context, stage: LoopStage) {
    let turn_id = matches!(stage, LoopStage::Finalized { .. }).then(|| TurnId::new("t1"));
    let notification = LoopStageNotification {
        session_id: SessionId::from(SESSION),
        run_id: RunId::new("r"),
        turn_id,
        stage,
    };
    root.emit::<LoopStageEvent>(support::agent_runtime_events::stage_event(notification))
        .unwrap();
}

/// SDV for 轮次结束不清理：单轮 `Finalized` 不结束失败序列，之后的询问仍继续恢复。
///
/// # Brief
/// 以轮次 `t1` 询问并成功压缩，发布阶段为 `Finalized` 的轮次阶段事件，再问两次：第二次压缩
/// 没有让会话再变小，仍然重试一次并记为停滞；第三次不再压缩、也没有可落盘的工具结果，
/// 与下游决定相同；压缩请求共 2 次。
#[tokio::test]
async fn finalized_stage_keeps_the_streak_so_recovery_continues() {
    let harness = harness(2, FakeResult::Success, true).await;

    let first = run_ask(&harness.root, downstream()).await;
    emit_stage(
        &harness.root,
        LoopStage::Finalized {
            finalize_complete: true,
            succeeded: true,
            stop_reason: None,
        },
    );
    let second = run_ask(&harness.root, downstream()).await;
    let third = run_ask(&harness.root, downstream()).await;

    assert_eq!(first, retry());
    assert_eq!(second, retry());
    assert_eq!(third, downstream());
    assert_eq!(harness.compact.requests().len(), 2);
}

/// SDV for 运行结束清理：`LoopEnd` 之后新的运行为同一会话重新获得一次触发资格。
///
/// # Brief
/// 以轮次 `t1` 询问并成功压缩，发布阶段为 `LoopEnd` 的运行阶段事件，再以同一运行询问，
/// 断言压缩请求 2 次、两次的回答都是继续本轮。
#[tokio::test]
async fn loop_end_clears_the_run_so_a_new_run_can_compact_again() {
    let harness = harness(2, FakeResult::Success, true).await;

    let first = run_ask(&harness.root, downstream()).await;
    emit_stage(
        &harness.root,
        LoopStage::LoopEnd {
            outcome: LoopOutcome::Completed,
            stop_reason: None,
            turn_count: 1,
        },
    );
    harness.session.set_messages(messages(2));
    let second = run_ask(&harness.root, downstream()).await;

    assert_eq!(first, retry());
    assert_eq!(second, retry());
    assert_eq!(harness.compact.requests().len(), 2);
}

/// SDV for 成功请求恢复资格：长运行里一次成功模型请求之后，再次超限可再压缩一次。
///
/// # Brief
/// 以轮次 `t1` 询问并成功压缩，发布 `After(ModelRequest, Completed)`，再以同一运行询问，
/// 断言第二次仍会压缩、回答仍是继续本轮。
#[tokio::test]
async fn successful_model_request_ends_the_streak_for_a_later_over_limit() {
    let harness = harness(2, FakeResult::Success, true).await;

    let first = run_ask(&harness.root, downstream()).await;
    emit_stage(
        &harness.root,
        LoopStage::After {
            phase: Phase::ModelRequest,
            result: PhaseResult::Completed,
            skipped: None,
            error: None,
            tool_call_count: None,
        },
    );
    harness.session.set_messages(messages(2));
    let second = run_ask(&harness.root, downstream()).await;

    assert_eq!(first, retry());
    assert_eq!(second, retry());
    assert_eq!(harness.compact.requests().len(), 2);
}

/// SDV for 失败请求不结束失败序列：模型请求失败后压缩已停滞，不再调用压缩。
///
/// # Brief
/// 会话 2 条消息、压缩提交后只是多出摘要：前两次询问都以压缩原因重试，第二次之后压缩
/// 停滞；发布 `After(ModelRequest, Failed)` 后再次询问，断言不再调用压缩（请求仍为 2 次）、
/// 回答与下游决定相同。
#[tokio::test]
async fn failed_model_request_keeps_the_streak() {
    let harness = harness(2, FakeResult::NoShrink, true).await;

    let first = run_ask(&harness.root, downstream()).await;
    let second = run_ask(&harness.root, downstream()).await;
    emit_stage(
        &harness.root,
        LoopStage::After {
            phase: Phase::ModelRequest,
            result: PhaseResult::Failed,
            skipped: None,
            error: None,
            tool_call_count: None,
        },
    );
    let third = run_ask(&harness.root, downstream()).await;

    assert_eq!(first, retry());
    assert_eq!(second, retry());
    assert_eq!(third, downstream());
    assert_eq!(harness.compact.requests().len(), 2);
}

/// SDV for 会话关闭清理：发布 `session.closed` 后，同一轮次再次询问能重新触发压缩。
///
/// # Brief
/// 以轮次 `t1` 询问并成功压缩，发布该会话的 `session.closed`，再以同一轮次 `t1` 询问，
/// 断言压缩请求 2 次、两次的回答都是继续本轮。
#[tokio::test]
async fn session_closed_clears_the_turn_so_the_same_turn_can_compact_again() {
    let harness = harness(2, FakeResult::Success, true).await;

    let first = run_ask(&harness.root, downstream()).await;
    harness
        .root
        .emit::<SessionClosedEvent>(envelope_for::<SessionClosedEvent, _>(
            &SessionId::from(SESSION),
            SessionClosedPayload {
                cwd: None,
                reason: SessionCloseReason::Other,
            },
        ))
        .unwrap();
    harness.session.set_messages(messages(2));
    let second = run_ask(&harness.root, downstream()).await;

    assert_eq!(first, retry());
    assert_eq!(second, retry());
    assert_eq!(harness.compact.requests().len(), 2);
}

/// SDV for 超限续推询问：压缩成功后回答继续本轮，压缩范围只到当前轮以前。
///
/// # Brief
/// 发布错误原因为超限的续推询问，断言压缩请求 1 次、触发来源为响应式、方向为 `UpTo`、
/// 分界是最后一条用户消息，回答为继续。
#[tokio::test]
async fn context_limit_error_requests_reactive_compaction_and_continues() {
    let harness = harness(2, FakeResult::Success, true).await;

    let answer = run_ask(&harness.root, downstream()).await;

    assert_eq!(
        harness.compact.requests(),
        vec![RequestRecord {
            committed: true,
            trigger: CompactTrigger::Reactive,
            model: "model-a".to_owned(),
            instructions: None,
            direction: Some(CompactDirection::UpTo),
            message_id: Some(MessageId("m1".to_owned())),
            persisted_results: 0,
        }]
    );
    assert_eq!(answer, retry());
}

/// SDV for 非超限错误：不触发压缩，回答与下游决定相同。
///
/// # Brief
/// 发布错误原因为 `HandlerFailed` 的续推询问，断言压缩请求 0 次且回答与下游决定相同。
#[tokio::test]
async fn other_error_does_not_request_compaction() {
    let harness = harness(2, FakeResult::Success, true).await;
    let answer = harness
        .root
        .waterfall::<LoopContinuationWaterfall, _, _>(
            ask("t1", Some(LoopErrorReason::HandlerFailed)),
            |_| async move { Ok(downstream()) },
        )
        .await
        .unwrap();

    assert!(harness.compact.requests().is_empty());
    assert_eq!(answer, downstream());
}

/// SDV for 会话消息不足：不触发压缩，也不发布过程事件。
///
/// # Brief
/// 会话只有 1 条消息时发布超限续推询问，断言压缩请求 0 次、过程事件 0 条、回答与下游决定相同。
#[tokio::test]
async fn too_few_messages_does_not_request_compaction() {
    let harness = harness(1, FakeResult::Success, true).await;

    let answer = run_ask(&harness.root, downstream()).await;

    assert!(harness.compact.requests().is_empty());
    assert!(harness.started.lock().unwrap().is_empty());
    assert!(harness.deltas.lock().unwrap().is_empty());
    assert!(harness.ended.lock().unwrap().is_empty());
    assert_eq!(answer, downstream());
}

/// SDV for 压缩缺模型：解析不到模型时不调用压缩；没有可落盘的工具结果时按原错误结束。
///
/// # Brief
/// 不挂载模型运行时，发布超限续推询问，断言压缩请求 0 次、回答与下游决定相同。
#[tokio::test]
async fn missing_model_without_tool_results_ends_the_run() {
    let harness = harness(2, FakeResult::Success, false).await;

    let answer = run_ask(&harness.root, downstream()).await;

    assert!(harness.compact.requests().is_empty());
    assert_eq!(answer, downstream());
}

/// SDV for 压缩停滞：提交后没有让会话变小的压缩只再重试一次，之后不再调用。
///
/// # Brief
/// 会话 2 条消息、压缩提交后只是多出摘要：连续发布三次超限续推询问，前两次以压缩原因
/// 重试，第三次与下游决定相同；压缩请求共 2 次，用户消息始终保留。
#[tokio::test]
async fn compaction_that_stops_shrinking_is_retried_once_then_skipped() {
    let harness = harness(2, FakeResult::NoShrink, true).await;

    let first = run_ask(&harness.root, downstream()).await;
    let second = run_ask(&harness.root, downstream()).await;
    let third = run_ask(&harness.root, downstream()).await;

    assert_eq!(first, retry());
    assert_eq!(second, retry());
    assert_eq!(third, downstream());
    assert_eq!(harness.compact.requests().len(), 2);
    assert!(message_ids(&harness.session.messages_snapshot()).contains(&"m1".to_owned()));
}

/// SDV for 会话里没有用户消息：定不出当前轮，不压缩也不改会话。
///
/// # Brief
/// 会话只有两条摘要、压缩失败：断言压缩请求 0 次、回答与下游决定相同、消息不变。
#[tokio::test]
async fn session_without_user_message_is_left_alone() {
    let harness = harness(2, FakeResult::Failed, true).await;
    harness
        .session
        .set_messages(vec![summary_message("a"), summary_message("b")]);

    let answer = run_ask(&harness.root, downstream()).await;

    assert!(harness.compact.requests().is_empty());
    assert_eq!(answer, downstream());
    assert_eq!(harness.session.messages_snapshot().len(), 2);
}

/// SDV for 防循环：压缩进行中又收到一次续推询问时不重复触发。
///
/// # Brief
/// 压缩服务收到请求后暂不返回，同一会话并发发布两次超限续推询问，断言压缩请求 1 次，
/// 先返回的询问的回答与下游决定相同。
#[tokio::test]
async fn concurrent_asks_trigger_only_one_compaction() {
    let harness = harness(2, FakeResult::Success, true).await;
    let (release, gate) = tokio::sync::oneshot::channel();
    *harness.compact.gate.lock().unwrap() = Some(gate);

    // 两个询问各自作为独立任务发布：先进入的在压缩返回前一直等待，后进入的应直接返回。
    let first_root = harness.root.clone();
    let second_root = harness.root.clone();
    let first = tokio::spawn(async move { run_ask(&first_root, downstream()).await });
    let second = tokio::spawn(async move { run_ask(&second_root, downstream()).await });
    // 压缩请求登记后再放行：此前压缩服务一直暂挂。
    let deadline = Instant::now() + Duration::from_secs(5);
    while harness.compact.requests().is_empty() {
        assert!(
            Instant::now() < deadline,
            "the first ask must request a compaction"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    release.send(()).unwrap();
    let first = first.await.unwrap();
    let second = second.await.unwrap();

    assert_eq!(harness.compact.requests().len(), 1);
    // 一个询问等压缩完成后回答继续重试，另一个直接把下游决定原样返回。
    assert_ne!(first, second);
    assert!(
        first == retry() || second == retry(),
        "one ask must answer the retry"
    );
    assert!(
        first == downstream() || second == downstream(),
        "one ask must return the downstream decision"
    );
}

/// SDV for 压缩失败事件：压缩服务返回失败时发布带错误的 `ended`。
///
/// # Brief
/// 压缩服务返回失败，发布超限续推询问，断言 `ended` 1 条、原因为 `Auto`、`error` 非空；
/// 会话里没有可落盘的工具结果，回答与下游决定相同。
#[tokio::test]
async fn failed_reactive_compaction_publishes_ended_with_error() {
    let harness = harness(2, FakeResult::Failed, true).await;

    let answer = run_ask(&harness.root, downstream()).await;

    let ended = harness.ended.lock().unwrap();
    assert_eq!(ended.len(), 1);
    assert_eq!(ended[0].reason, CompactionEndReason::Auto);
    assert!(ended[0].error.is_some());
    assert_eq!(answer, downstream());
}

/// SDV for 压缩被中止：结束事件不带错误，没有摘要增量。
///
/// # Brief
/// 压缩服务返回中止，发布超限续推询问，断言 `ended` 1 条、原因为 `Aborted`、`error` 为空，
/// `delta` 0 条，回答与下游决定相同。
#[tokio::test]
async fn aborted_reactive_compaction_publishes_aborted_without_error() {
    let harness = harness(2, FakeResult::Aborted, true).await;

    let answer = run_ask(&harness.root, downstream()).await;

    assert_eq!(harness.deltas.lock().unwrap().len(), 0);
    let ended = harness.ended.lock().unwrap();
    assert_eq!(ended.len(), 1);
    assert_eq!(ended[0].reason, CompactionEndReason::Aborted);
    assert_eq!(ended[0].error, None);
    assert_eq!(answer, downstream());
}

/// SDV for 中止不改当前轮：压缩被中止时不再落盘当前轮里的工具结果，按下游决定结束。
///
/// # Brief
/// 会话 `[u0, t0, t1, u1, t2, t3, t4, t5]`、压缩被中止：压缩请求之前当前轮以前的两组已经
/// 落盘（先落盘再压缩），中止后当前轮里的四组保持原文，回答与下游决定相同。
#[tokio::test]
async fn aborted_compaction_stops_before_the_current_turn_is_offloaded() {
    let harness = tool_harness(FakeResult::Aborted).await;

    let answer = run_ask(&harness.root, downstream()).await;

    assert_eq!(answer, downstream());
    assert_eq!(persisted_results(&harness.session.messages_snapshot()), 2);
    assert_eq!(
        tool_results(&harness.session.messages_snapshot())[2],
        "x".repeat(LONG_RESULT)
    );
}

/// SDV for 先落盘再压缩：请求压缩之前，当前轮以前的历史工具结果已经落盘为预览。
///
/// # Brief
/// 会话 `[u0, t0, t1, u1, t2, t3, t4, t5]`、压缩成功，发布超限续推询问，断言压缩请求发起时
/// 已有 2 条结果落盘，最终 `t0`、`t1` 带落盘预览，`t2` 到 `t5` 保持原文，回答是继续本轮。
#[tokio::test]
async fn history_tool_results_are_offloaded_before_compaction() {
    let harness = tool_harness(FakeResult::Success).await;

    let answer = run_ask(&harness.root, downstream()).await;

    let requests = harness.compact.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].persisted_results, 2);
    assert_eq!(answer, retry());
    // 压缩提交后，已落盘的那段历史被摘要替换；当前轮里的四组结果保持原文。
    assert_eq!(
        message_ids(&harness.session.messages_snapshot())[1..],
        ["u1", "t2", "t3", "t4", "t5"]
    );
    assert_eq!(tool_results(&harness.session.messages_snapshot()).len(), 4);
}

/// SDV for 压缩范围：请求只覆盖当前轮以前，摘要也只替换这一段，当前轮的消息原样保留。
///
/// # Brief
/// 会话 `[u0, t0, t1, u1, t2, t3, t4, t5]`、压缩成功，发布超限续推询问，断言请求的方向是
/// `UpTo`、分界是 `u1`，提交后从 `u1` 开始的消息与提交前完全一致。
#[tokio::test]
async fn compaction_only_replaces_history_before_the_current_turn() {
    let harness = tool_harness(FakeResult::Success).await;
    let before = harness.session.messages_snapshot();
    let current = message_ids(&before)
        .iter()
        .position(|id| id == "u1")
        .unwrap();

    run_ask(&harness.root, downstream()).await;

    let requests = harness.compact.requests();
    assert_eq!(requests[0].direction, Some(CompactDirection::UpTo));
    assert_eq!(requests[0].message_id, Some(MessageId("u1".to_owned())));
    let after = harness.session.messages_snapshot();
    assert_eq!(after.len(), before.len() - 2);
    assert_eq!(message_ids(&after[1..]), message_ids(&before[current..]));
    assert_eq!(tool_results(&after), tool_results(&before[current..]));
}

/// SDV for 压缩失败继续落盘：压缩失败后连当前轮里较早的工具结果也落盘，最近两组保留。
///
/// # Brief
/// 会话 `[u0, t0, t1, u1, t2, t3, t4, t5]`、压缩每次失败：第一次询问落盘 4 条结果（历史
/// 2 条、当前轮 2 条）并以兜底原因重试；第二次询问没有可落盘的结果，与下游决定相同。
#[tokio::test]
async fn failed_compaction_keeps_offloading_tool_results() {
    let harness = tool_harness(FakeResult::Failed).await;

    let first = run_ask(&harness.root, downstream()).await;
    let second = run_ask(&harness.root, downstream()).await;

    assert_eq!(first, fallback());
    let snapshot = harness.session.messages_snapshot();
    assert_eq!(persisted_results(&snapshot), 4);
    assert_eq!(
        tool_results(&snapshot)[4..],
        vec!["x".repeat(LONG_RESULT); 2]
    );
    assert_eq!(
        message_ids(&snapshot),
        ["u0", "t0", "t1", "u1", "t2", "t3", "t4", "t5"]
    );
    assert_eq!(second, downstream());
    assert_eq!(harness.compact.requests().len(), 2);
}

/// SDV for 媒体服务缺席：工具结果无法落盘时保留原文，压缩又失败则按原错误结束。
///
/// # Brief
/// 不挂载会话媒体服务，会话 `[u0, t0, t1, u1, t2, t3, t4, t5]`、压缩失败，断言回答与下游
/// 决定相同，工具结果全部保持原文。
#[tokio::test]
async fn missing_media_service_leaves_tool_results_alone() {
    let harness = mount(tool_messages(), FakeResult::Failed, true, false).await;

    let answer = run_ask(&harness.root, downstream()).await;

    assert_eq!(answer, downstream());
    assert_eq!(persisted_results(&harness.session.messages_snapshot()), 0);
    assert_eq!(
        tool_results(&harness.session.messages_snapshot())[0],
        "x".repeat(LONG_RESULT)
    );
}

/// SDV for 按预算裁剪：每次裁剪只裁到预算为止，重试仍超限时下一次从剩下的最旧一条继续。
///
/// # Brief
/// 六条结果每条预估约 10 万 token、压缩每次失败（预算 5 万 token）：每次裁剪只落盘一条结果。
/// 第一次询问先裁历史里最旧的一条，压缩失败后又裁一条，以兜底原因重试；之后每次询问各裁
/// 一条，共三次兜底重试；第四次没有可落盘的结果，与下游决定相同，最近两组始终保持原文。
#[tokio::test]
async fn trims_one_budget_chunk_per_ask_when_results_are_huge() {
    let harness = mount(huge_tool_messages(), FakeResult::Failed, true, true).await;

    let first = run_ask(&harness.root, downstream()).await;
    let flags_after_first = persisted_flags(&harness.session);
    let second = run_ask(&harness.root, downstream()).await;
    let flags_after_second = persisted_flags(&harness.session);
    let third = run_ask(&harness.root, downstream()).await;
    let fourth = run_ask(&harness.root, downstream()).await;

    assert_eq!(first, fallback());
    assert_eq!(
        flags_after_first,
        vec![true, true, false, false, false, false]
    );
    assert_eq!(second, fallback());
    assert_eq!(
        flags_after_second,
        vec![true, true, true, false, false, false]
    );
    assert_eq!(third, fallback());
    assert_eq!(
        persisted_flags(&harness.session),
        vec![true, true, true, true, false, false]
    );
    assert_eq!(fourth, downstream());
}

/// SDV for 图片也裁：当前轮以前的图片结果在压缩之前落盘为会话媒体，块数组里换成引用。
///
/// # Brief
/// 会话 `[u0, 图片结果, u1, t2, t3]`、压缩失败：图片块换成带路径的文本引用，同一结果里的
/// 文本块保留；当前轮里的两组结果受保护，落盘 1 条后以兜底原因重试。
#[tokio::test]
async fn image_results_are_offloaded_too() {
    let harness = mount(image_messages(), FakeResult::Failed, true, true).await;

    let answer = run_ask(&harness.root, downstream()).await;

    assert_eq!(answer, fallback());
    let Message::Assistant(image) = &harness.session.messages_snapshot()[1] else {
        panic!("the image result must stay in the session");
    };
    let MessageBlock::ToolResult { content, .. } = &image.content[1] else {
        panic!("the message must still carry the tool result");
    };
    let blocks = content.as_array().expect("array content");
    assert_eq!(blocks[0]["text"], "screenshot taken");
    let reference = blocks[1]["text"].as_str().expect("image reference");
    assert!(reference.starts_with("<persisted-output>"));
    assert!(reference.contains("image/png") && reference.contains("saved to: "));
}

/// SDV for 压缩成功：开始、摘要增量、结束各发布一条且操作标识相同。
///
/// # Brief
/// 压缩服务返回成功，发布超限续推询问，断言 `started`、`delta`、`ended` 各 1 条、
/// 操作标识相同，`ended` 的触发来源为响应式。
#[tokio::test]
async fn successful_reactive_compaction_publishes_started_delta_ended_once() {
    let harness = harness(2, FakeResult::Success, true).await;

    run_ask(&harness.root, downstream()).await;

    let started = harness.started.lock().unwrap();
    let deltas = harness.deltas.lock().unwrap();
    let ended = harness.ended.lock().unwrap();
    assert_eq!(started.len(), 1);
    assert_eq!(started[0].trigger, CompactTrigger::Reactive);
    assert_eq!(deltas.len(), 1);
    assert_eq!(deltas[0].text, SUMMARY_MARKER);
    assert_eq!(ended.len(), 1);
    assert_eq!(ended[0].trigger, CompactTrigger::Reactive);
    assert_eq!(ended[0].operation_id, started[0].operation_id);
    assert_eq!(deltas[0].operation_id, started[0].operation_id);
}

/// 发布一次手动压缩 hook，返回决策种类：`"continue"`、`"use_result"`，或以错误结束时的
/// `"error"`。
async fn ask_manual(root: &Context, instructions: Option<&str>) -> &'static str {
    let decision = root
        .waterfall::<CompactManualRequestedEvent, _, _>(
            CompactManualRequestedArgs {
                session_id: SessionId::from(SESSION),
                trigger: CompactTrigger::Manual,
                custom_instructions: instructions.map(str::to_owned),
                interceptable: true,
            },
            |_| async move { Ok(CompactManualRequestedDecision::Continue) },
        )
        .await;
    match decision {
        Ok(CompactManualRequestedDecision::Continue) => "continue",
        Ok(CompactManualRequestedDecision::UseCompactionResult(_)) => "use_result",
        Err(_) => "error",
    }
}

/// SDV for 仅响应式模式：开关开启时手动压缩被接管，自定义指令原样传给摘要生成。
///
/// # Brief
/// 把 `CODEAGENT_FORCE_REACTIVE_ONLY` 设为 `1`，发布带自定义指令的手动压缩 hook，断言
/// 摘要生成 1 次、触发来源为响应式、自定义指令原样传入，决策为使用响应式压缩结果。
#[tokio::test]
async fn manual_request_is_taken_over_in_reactive_only_mode() {
    let _env = support::env_lock::env_lock();
    let harness = harness(2, FakeResult::Success, true).await;
    // SAFETY: 本用例持有环境变量锁，串行改动进程级开关。
    unsafe { std::env::set_var("CODEAGENT_FORCE_REACTIVE_ONLY", "1") };

    let decision = ask_manual(&harness.root, Some("聚焦接口")).await;
    // SAFETY: 同上；在断言前恢复，避免影响后续用例。
    unsafe { std::env::remove_var("CODEAGENT_FORCE_REACTIVE_ONLY") };

    assert_eq!(decision, "use_result");
    assert_eq!(
        harness.compact.requests(),
        vec![RequestRecord {
            committed: false,
            trigger: CompactTrigger::Reactive,
            model: "model-a".to_owned(),
            instructions: Some("聚焦接口".to_owned()),
            direction: None,
            message_id: None,
            persisted_results: 0,
        }]
    );
}

/// SDV for 仅响应式模式：开关关闭时手动压缩走原有路径。
///
/// # Brief
/// 不设置 `CODEAGENT_FORCE_REACTIVE_ONLY`，发布手动压缩 hook，断言决策为继续、压缩请求 0 次。
#[tokio::test]
async fn manual_request_continues_when_reactive_only_mode_is_off() {
    let _env = support::env_lock::env_lock();
    // SAFETY: 本用例持有环境变量锁，串行改动进程级开关。
    unsafe { std::env::remove_var("CODEAGENT_FORCE_REACTIVE_ONLY") };
    let harness = harness(2, FakeResult::Success, true).await;

    let decision = ask_manual(&harness.root, None).await;

    assert_eq!(decision, "continue");
    assert!(harness.compact.requests().is_empty());
}

/// SDV for 仅响应式模式：响应式路径生成失败时不回退，事件以错误结束。
///
/// # Brief
/// 开关开启且摘要生成返回失败，发布手动压缩 hook，断言事件以错误结束，`ended` 1 条且带
/// 错误信息。
#[tokio::test]
async fn manual_request_fails_without_fallback_when_reactive_compaction_fails() {
    let _env = support::env_lock::env_lock();
    let harness = harness(2, FakeResult::Failed, true).await;
    // SAFETY: 本用例持有环境变量锁，串行改动进程级开关。
    unsafe { std::env::set_var("CODEAGENT_FORCE_REACTIVE_ONLY", "1") };

    let decision = ask_manual(&harness.root, None).await;
    // SAFETY: 同上；在断言前恢复，避免影响后续用例。
    unsafe { std::env::remove_var("CODEAGENT_FORCE_REACTIVE_ONLY") };

    assert_eq!(decision, "error");
    let ended = harness.ended.lock().unwrap();
    assert_eq!(ended.len(), 1);
    assert!(ended[0].error.is_some());
}

/// SDV for 仅响应式模式：响应式路径生成被中止时不回退，事件以错误结束。
///
/// # Brief
/// 开关开启且摘要生成返回中止，发布手动压缩 hook，断言事件以错误结束，`ended` 1 条、
/// 原因为 `Aborted`、不带错误信息。
#[tokio::test]
async fn manual_request_errors_without_fallback_when_reactive_compaction_aborts() {
    let _env = support::env_lock::env_lock();
    let harness = harness(2, FakeResult::Aborted, true).await;
    // SAFETY: 本用例持有环境变量锁，串行改动进程级开关。
    unsafe { std::env::set_var("CODEAGENT_FORCE_REACTIVE_ONLY", "1") };

    let decision = ask_manual(&harness.root, None).await;
    // SAFETY: 同上；在断言前恢复，避免影响后续用例。
    unsafe { std::env::remove_var("CODEAGENT_FORCE_REACTIVE_ONLY") };

    assert_eq!(decision, "error");
    let ended = harness.ended.lock().unwrap();
    assert_eq!(ended.len(), 1);
    assert_eq!(ended[0].reason, CompactionEndReason::Aborted);
    assert_eq!(ended[0].error, None);
}

/// SDV for 仅响应式模式：接管成功时不发布 `delta` 与成功的 `ended`。
///
/// # Brief
/// 开关开启，发布手动压缩 hook，断言决策为使用响应式压缩结果，`started` 1 条，`delta` 与
/// `ended` 都是 0 条：成功事件由压缩主流程在提交成功之后发布。
#[tokio::test]
async fn manual_request_publishes_no_success_events_before_commit() {
    let _env = support::env_lock::env_lock();
    let harness = harness(2, FakeResult::Success, true).await;
    // SAFETY: 本用例持有环境变量锁，串行改动进程级开关。
    unsafe { std::env::set_var("CODEAGENT_FORCE_REACTIVE_ONLY", "1") };

    let decision = ask_manual(&harness.root, None).await;
    // SAFETY: 同上；在断言前恢复，避免影响后续用例。
    unsafe { std::env::remove_var("CODEAGENT_FORCE_REACTIVE_ONLY") };

    assert_eq!(decision, "use_result");
    assert_eq!(harness.started.lock().unwrap().len(), 1);
    assert_eq!(
        harness.started.lock().unwrap()[0].trigger,
        CompactTrigger::Reactive
    );
    assert_eq!(harness.deltas.lock().unwrap().len(), 0);
    assert_eq!(harness.ended.lock().unwrap().len(), 0);
}

/// SDV for 日志脱敏：失败时的日志行不含错误正文，也不含摘要正文。
///
/// # Brief
/// 压缩服务返回带标记文本的失败，采集目标为响应式插件的日志行，断言都不包含该标记文本，
/// 且至少有一行记录了错误种类。
#[tokio::test]
async fn log_lines_never_contain_summary_or_error_text() {
    let harness = harness(2, FakeResult::Failed, true).await;
    let captured: Arc<Mutex<Vec<String>>> = Arc::default();
    let subscriber = capturing_subscriber(Arc::clone(&captured));
    // 插件的日志经 Cordis 的执行器线程发出，线程局部的默认订阅器收不到；本目录只有这一个
    // 用例采集日志，因此装成进程级全局订阅器。全局订阅器只能设置一次，重复设置时沿用已有的。
    let _ = tracing::subscriber::set_global_default(subscriber);

    run_ask(&harness.root, downstream()).await;

    let lines = captured.lock().unwrap().clone();
    assert!(
        lines.iter().any(|line| line.contains("compact_reactive")),
        "the reactive plugin must log its failure: {lines:?}"
    );
    for line in &lines {
        assert!(!line.contains(ERROR_MARKER), "error text leaked: {line}");
        assert!(
            !line.contains(SUMMARY_MARKER),
            "summary text leaked: {line}"
        );
    }
}

/// 只记录目标以 `codeagent_compact_reactive` 开头的日志行；正文取 `message` 字段。
#[derive(Clone, Default)]
struct ReactiveLogs {
    targets: Arc<Mutex<Vec<String>>>,
    lines: Arc<Mutex<Vec<String>>>,
}

impl ReactiveLogs {
    fn new(lines: Arc<Mutex<Vec<String>>>) -> Self {
        Self {
            targets: Arc::default(),
            lines,
        }
    }
}

impl tracing::Subscriber for ReactiveLogs {
    fn enabled(&self, metadata: &tracing::Metadata<'_>) -> bool {
        metadata.target().starts_with("codeagent_compact_reactive")
    }

    fn new_span(&self, _attributes: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(1)
    }

    fn record(&self, _span: &tracing::span::Id, _values: &tracing::span::Record<'_>) {}

    fn record_follows_from(&self, _span: &tracing::span::Id, _follows: &tracing::span::Id) {}

    fn event(&self, event: &tracing::Event<'_>) {
        if !self.enabled(event.metadata()) {
            return;
        }
        let mut fields = AllFields {
            text: format!("{} ", event.metadata().target()),
        };
        event.record(&mut fields);
        let mut targets = self.targets.lock().unwrap();
        targets.push(event.metadata().target().to_owned());
        self.lines.lock().unwrap().push(fields.text);
    }

    fn enter(&self, _span: &tracing::span::Id) {}

    fn exit(&self, _span: &tracing::span::Id) {}
}

struct AllFields {
    text: String,
}

impl tracing::field::Visit for AllFields {
    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        if field.name() == "message" {
            self.text.push_str(&format!("{value:?} "));
        } else {
            // 属性只记录字段名：值可能是会话标识等自由文本，脱敏断言只看正文与错误码。
            self.text.push_str(&format!("{:?}=… ", field.name()));
        }
    }
}

fn capturing_subscriber(lines: Arc<Mutex<Vec<String>>>) -> ReactiveLogs {
    ReactiveLogs::new(lines)
}
