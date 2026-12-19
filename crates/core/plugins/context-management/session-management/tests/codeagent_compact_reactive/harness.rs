//! `codeagent_compact_reactive` 的夹具：按脚本给出结果的压缩服务、运行时形态的会话消息、
//! 事件监听与流程日志采集。

use super::support::window_model::mount_window_model;
use agent_runtime_contracts::execution_and_scheduling::Continuation;
use agent_runtime_contracts::execution_and_scheduling::{
    ErrorPhase, LoopError, LoopErrorReason, RunId, TurnSummary,
};
use agent_runtime_contracts::services::execution_and_scheduling::events::{
    LoopContinuationWaterfall, LoopStageEvent,
};
use agent_runtime_contracts::services::execution_and_scheduling::loop_events::LoopContinuationInput;
use agent_runtime_contracts::services::execution_and_scheduling::{
    LoopStage, LoopStageNotification,
};
use codeagent_plugin_session_management::codeagent::compact_reactive::TRIMMED_RESULT_PLACEHOLDER;
use codeagent_plugin_session_management::plugin::codeagent::compact_reactive::CompactReactivePlugin;
use context_management_contracts::BoxFuture;
use context_management_contracts::ToolCallId;
use context_management_contracts::session::MessageRevision;
use context_management_contracts::session::{
    ConversationMessage, ConversationMessageExt, Message, MessageBlock, MessageExt, MessageId,
};
use context_management_contracts::session_management::compact::{
    CompactApi, CompactDirection, CompactEngine, CompactError, CompactManualRequestedArgs,
    CompactManualRequestedDecision, CompactRequest, CompactTrigger, CompactionCommitted,
    CompactionDelta, CompactionEnded, CompactionFailure, CompactionStarted,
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
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

/// 会话标识：会话媒体要求标识形如 UUID，否则落盘会被拒绝。
pub(crate) const SESSION: &str = "33333333-3333-4333-8333-333333333333";
pub(crate) const RETRY_SOURCE: &str = "compact-reactive";
pub(crate) const RETRY_REASON: &str = "reactive_compact_retry";
pub(crate) const ERROR_MARKER: &str = "SECRET-ERROR-MARKER-7f3a";
pub(crate) const SUMMARY_MARKER: &str = "SECRET-SUMMARY-MARKER-91c0";
/// 压缩引擎在摘要请求本身超限时返回的错误种类。
pub(crate) const PROMPT_TOO_LONG: &str = "PromptTooLong";
/// 预估约 10 万 token 的结果：超过一次裁剪的预算（5 万 token），一次只裁一条。
pub(crate) const HUGE_RESULT: usize = 400_000_usize;
/// 恢复流程里最多裁剪的次数。
pub(crate) const MAX_TRIM_STEPS: usize = 3_usize;
/// 采集日志的用例专用的会话标识：多个用例共用一个进程级日志订阅器，按它筛出本用例的日志行。
pub(crate) const LOG_SESSION: &str = "44444444-4444-4444-8444-444444444444";

pub(crate) fn continuation(is_continue: bool, source: &str, reason: &str) -> Continuation {
    Continuation {
        is_continue,
        source: source.to_owned(),
        reason: reason.to_owned(),
        input: None,
    }
}

pub(crate) fn downstream() -> Continuation {
    continuation(false, "test", "chain_end")
}

pub(crate) fn retry() -> Continuation {
    continuation(true, RETRY_SOURCE, RETRY_REASON)
}

/// 压缩写入的摘要消息：带 `isCompactSummary` 标记的 user 消息。
pub(crate) fn summary_message(text: &str) -> Message {
    let mut body = ConversationMessage::new(vec![MessageBlock::Text {
        text: text.to_owned(),
    }]);
    body.head
        .meta
        .insert("isCompactSummary".to_owned(), serde_json::Value::Bool(true));
    Message::User(body)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FakeResult {
    /// 压缩提交，范围内的事实被一条摘要替换。
    Success,
    /// 压缩提交，但内容只是一对一改写：会话规模没有变小。
    NoShrink,
    /// 摘要请求本身超限，压缩没有提交。
    TooLarge,
    Aborted,
    Failed,
}

pub(crate) fn failure(result: FakeResult, operation_id: &str) -> CompactionFailure {
    match result {
        FakeResult::Aborted => CompactionFailure::Aborted {
            operation_id: operation_id.to_owned(),
        },
        FakeResult::TooLarge => CompactionFailure::Failed {
            kind: "prompt_too_long",
            error: PROMPT_TOO_LONG.to_owned(),
            operation_id: operation_id.to_owned(),
        },
        _ => CompactionFailure::Failed {
            kind: "engine",
            error: ERROR_MARKER.to_owned(),
            operation_id: operation_id.to_owned(),
        },
    }
}

/// 模拟压缩主流程按范围提交：定向请求只替换 `message_id` 这条消息之前的内容；不带范围的
/// 请求压缩整个会话。范围里没有消息时与引擎一样以失败结束；失败与中止不改会话；
/// `NoShrink` 表示提交了但内容一对一改写，会话规模不变。
pub(crate) fn commit(
    session: &super::support::FakeSession,
    result: FakeResult,
    request: &CompactRequest,
) -> Result<(), CompactionFailure> {
    if matches!(
        result,
        FakeResult::Aborted | FakeResult::TooLarge | FakeResult::Failed | FakeResult::NoShrink
    ) {
        return match result {
            FakeResult::NoShrink => Ok(()),
            _ => Err(failure(result, &request.operation_id)),
        };
    }
    let mut messages = session.messages_snapshot();
    let pivot = request
        .message_id
        .as_ref()
        .and_then(|id| messages.iter().position(|message| &message.head().id == id));
    match (request.message_id.is_none(), pivot) {
        (true, _) => {
            session.set_messages(vec![summary_message(SUMMARY_MARKER)]);
            Ok(())
        }
        (false, None | Some(0)) => Err(failure(FakeResult::Failed, &request.operation_id)),
        (false, Some(pivot)) => {
            messages.splice(..pivot, [summary_message(SUMMARY_MARKER)]);
            session.set_messages(messages);
            Ok(())
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct RequestRecord {
    /// `true` 表示经 `request_compaction`（提交），`false` 表示经 `generate_summary`（只生成）。
    pub(crate) committed: bool,
    pub(crate) trigger: CompactTrigger,
    pub(crate) model: String,
    pub(crate) instructions: Option<String>,
    pub(crate) direction: Option<CompactDirection>,
    pub(crate) message_id: Option<MessageId>,
    /// 请求发起时已经换成占位文本的工具结果条数。
    pub(crate) trimmed_results: usize,
}

/// 按脚本依次给出结果的压缩服务：每次请求取脚本里的下一个结果，用完后重复最后一个。
#[derive(Clone)]
pub(crate) struct FakeCompact {
    pub(crate) requests: Arc<Mutex<Vec<RequestRecord>>>,
    pub(crate) script: Arc<Mutex<VecDeque<FakeResult>>>,
    pub(crate) gate: Arc<Mutex<Option<tokio::sync::oneshot::Receiver<()>>>>,
    /// 压缩提交后改写的会话。
    pub(crate) session: super::support::FakeSession,
}

impl FakeCompact {
    fn new(script: &[FakeResult], session: super::support::FakeSession) -> Self {
        Self {
            requests: Arc::default(),
            script: Arc::new(Mutex::new(script.iter().copied().collect())),
            gate: Arc::default(),
            session,
        }
    }

    pub(crate) fn requests(&self) -> Vec<RequestRecord> {
        self.requests.lock().unwrap().clone()
    }

    fn next_result(&self) -> FakeResult {
        let mut script = self.script.lock().unwrap();
        if script.len() > 1_usize {
            script.pop_front()
        } else {
            script.front().copied()
        }
        .unwrap_or(FakeResult::Failed)
    }

    fn record(&self, request: &CompactRequest, committed: bool) {
        self.requests.lock().unwrap().push(RequestRecord {
            committed,
            trigger: request.trigger,
            model: request.model.model_id.clone(),
            instructions: request.custom_instructions.clone(),
            direction: request.direction,
            message_id: request.message_id.clone(),
            trimmed_results: trimmed_results(&self.session.messages_snapshot()),
        });
    }

    fn committed(
        &self,
        result: FakeResult,
        operation_id: &str,
    ) -> Result<CompactionCommitted, CompactionFailure> {
        match result {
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
                autocontinue: true,
            }),
            _ => Err(failure(result, operation_id)),
        }
    }

    fn summary(&self, result: FakeResult) -> Result<String, CompactError> {
        match result {
            FakeResult::Success | FakeResult::NoShrink => Ok(SUMMARY_MARKER.to_owned()),
            FakeResult::Aborted => Err(CompactError::Aborted),
            FakeResult::TooLarge => Err(CompactError::PromptTooLong),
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
        let result = self.next_result();
        let outcome = self.committed(result, &request.operation_id);
        let gate = self.gate.lock().unwrap().take();
        let session = self.session.clone();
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
    ) -> BoxFuture<
        'a,
        Result<
            context_management_contracts::session_management::compact::CompactSummary,
            CompactError,
        >,
    > {
        self.record(&request, false);
        let summary = self.summary(self.next_result()).map(Into::into);
        Box::pin(async move { summary })
    }

    fn register_engine(&self, _engine: Box<dyn CompactEngine>) -> Result<(), CompactError> {
        Ok(())
    }
}

pub(crate) fn messages(count: usize) -> Vec<Message> {
    (0..count)
        .map(|index| {
            super::support::user_message(&format!("m{index}"), &format!("message {index}"))
        })
        .collect()
}

/// 一轮模型交互里的助手消息：带一个工具调用。
pub(crate) fn assistant(id: &str) -> Message {
    let mut body = ConversationMessage::new(vec![MessageBlock::ToolUse {
        id: ToolCallId::new(id.to_owned()),
        name: "Bash".to_owned(),
        input: serde_json::json!({ "command": "ls" }),
    }]);
    body.head.id = MessageId(id.to_owned());
    Message::Assistant(body)
}

/// 一轮模型交互里的工具结果消息：角色为工具，内容是一条长度为 `units` 的文本结果。
pub(crate) fn tool_result(id: &str, units: usize) -> Message {
    let mut body = ConversationMessage::new(vec![MessageBlock::ToolResult {
        tool_use_id: ToolCallId::new(id.to_owned()),
        content: serde_json::Value::String("x".repeat(units)),
        is_error: false,
    }]);
    body.head.id = MessageId(format!("{id}-result"));
    Message::Tool(body)
}

/// 一轮模型交互：助手消息紧跟它的工具结果，与运行时写会话的形态一致。
pub(crate) fn round(id: &str, units: usize) -> Vec<Message> {
    vec![assistant(id), tool_result(id, units)]
}

/// 一轮模型交互，工具结果里有一条文本和一张 base64 图片。
pub(crate) fn image_round(id: &str) -> Vec<Message> {
    let mut call = ConversationMessage::new(vec![MessageBlock::ToolUse {
        id: ToolCallId::new(id.to_owned()),
        name: "Screenshot".to_owned(),
        input: serde_json::json!({}),
    }]);
    call.head.id = MessageId(id.to_owned());
    let mut result = ConversationMessage::new(vec![MessageBlock::ToolResult {
        tool_use_id: ToolCallId::new(id.to_owned()),
        content: serde_json::json!([
            { "type": "text", "text": "screenshot taken" },
            { "type": "image", "source": { "type": "base64", "media_type": "image/png", "data": "iVBORw0KGgo=" } }
        ]),
        is_error: false,
    }]);
    result.head.id = MessageId(format!("{id}-result"));
    vec![Message::Assistant(call), Message::Tool(result)]
}

/// `[u0, 一轮 t0, 一轮 t1, 一轮 t2, 一轮 t3, u1, 一轮 t4, 一轮 t5]`：每条结果约 10 万 token。
/// 最后一轮是 `t5`；它以前可裁的结果是 `t0`、`t1`、`t2`，`t3`、`t4` 属于受保护的最近两组。
pub(crate) fn huge_session() -> Vec<Message> {
    let mut messages = vec![super::support::user_message("u0", "第一问")];
    for id in ["t0", "t1", "t2", "t3"] {
        messages.extend(round(id, HUGE_RESULT));
    }
    messages.push(super::support::user_message("u1", "第二问"));
    for id in ["t4", "t5"] {
        messages.extend(round(id, HUGE_RESULT));
    }
    messages
}

pub(crate) fn tool_results(messages: &[Message]) -> Vec<String> {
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

pub(crate) fn trimmed_results(messages: &[Message]) -> usize {
    tool_results(messages)
        .iter()
        .filter(|text| text.as_str() == TRIMMED_RESULT_PLACEHOLDER)
        .count()
}

pub(crate) fn message_ids(messages: &[Message]) -> Vec<String> {
    messages
        .iter()
        .map(|message| message.head().id.0.clone())
        .collect()
}

pub(crate) struct Harness {
    pub(crate) _runtime: Runtime,
    pub(crate) root: Context,
    pub(crate) session: super::support::FakeSession,
    pub(crate) compact: FakeCompact,
    pub(crate) started: Arc<Mutex<Vec<CompactionStarted>>>,
    pub(crate) deltas: Arc<Mutex<Vec<CompactionDelta>>>,
    pub(crate) ended: Arc<Mutex<Vec<CompactionEnded>>>,
}

/// 没有工具结果的会话：`count` 条用户消息，模型可用。
pub(crate) async fn plain_harness(count: usize, script: &[FakeResult]) -> Harness {
    mount(messages(count), script, true).await
}

/// 带超大工具结果的夹具：每条结果约 10 万 token，一次裁剪只换掉一条。
pub(crate) async fn huge_harness(script: &[FakeResult]) -> Harness {
    mount(huge_session(), script, true).await
}

pub(crate) async fn mount(
    messages: Vec<Message>,
    script: &[FakeResult],
    with_model: bool,
) -> Harness {
    mount_at(SESSION, messages, script, with_model).await
}

pub(crate) async fn mount_at(
    key: &str,
    messages: Vec<Message>,
    script: &[FakeResult],
    with_model: bool,
) -> Harness {
    let (runtime, root) = super::support::runtime();
    let session = super::support::FakeSession::new();
    let session_id = SessionId::from(key);
    session.register(&session_id);
    session.set_messages(messages);
    root.plugin(super::support::FakeSessionPlugin, Arc::new(session.clone()))
        .await
        .unwrap();
    if with_model {
        mount_window_model(&root, 200_000).await;
    }
    let compact = mount_compact(&root, FakeCompact::new(script, session.clone())).await;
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

pub(crate) async fn mount_compact(root: &Context, compact: FakeCompact) -> FakeCompact {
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

/// 挂载压缩开始事件的监听。
pub(crate) async fn mount_started_listener(root: &Context) -> Arc<Mutex<Vec<CompactionStarted>>> {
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

pub(crate) async fn mount_delta_listener(root: &Context) -> Arc<Mutex<Vec<CompactionDelta>>> {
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

pub(crate) async fn mount_ended_listener(root: &Context) -> Arc<Mutex<Vec<CompactionEnded>>> {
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
pub(crate) fn ask(turn: &str, reason: Option<LoopErrorReason>) -> LoopContinuationInput {
    ask_at(SESSION, turn, reason)
}

/// 以 `session` 构造一次续推询问。
pub(crate) fn ask_at(
    session: &str,
    turn: &str,
    reason: Option<LoopErrorReason>,
) -> LoopContinuationInput {
    LoopContinuationInput {
        session_id: SessionId::from(session),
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

pub(crate) async fn run_ask(root: &Context, downstream: Continuation) -> Continuation {
    run_ask_at(root, SESSION, downstream).await
}

/// 向 `session` 发布一次错误原因为超限的续推询问。
pub(crate) async fn run_ask_at(
    root: &Context,
    session: &str,
    downstream: Continuation,
) -> Continuation {
    let input = ask_at(session, "t1", Some(LoopErrorReason::ContextLimitExceeded));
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
pub(crate) fn emit_stage(root: &Context, stage: LoopStage) {
    let turn_id = matches!(stage, LoopStage::Finalized { .. }).then(|| TurnId::new("t1"));
    let notification = LoopStageNotification {
        session_id: SessionId::from(SESSION),
        run_id: RunId::new("r"),
        turn_id,
        stage,
    };
    root.emit::<LoopStageEvent>(super::support::agent_runtime_events::stage_event(
        notification,
    ))
    .unwrap();
}

/// 流程日志的正文，按一次成功恢复里的出现顺序。
pub(crate) const FLOW_MESSAGES: [&str; 5] = [
    "compact_reactive_triggered",
    "compact_reactive_trim_finished",
    "compact_reactive_compaction_finished",
    "compact_reactive_retry",
    "compact_reactive_stopped",
];

/// 日志里保留取值的字段：都是计数、步骤或固定取值，不含会话内容。
pub(crate) const VALUE_FIELDS: [&str; 14] = [
    "attempt",
    "trim_step",
    "trimmed_results",
    "trimmed_images",
    "freed_tokens",
    "budget_tokens",
    "messages",
    "round_messages",
    "scope",
    "outcome",
    "error_kind",
    "messages_before",
    "messages_after",
    "reason",
];

/// 只记录目标以 `codeagent_compact_reactive` 开头的日志行；正文取 `message` 字段。
#[derive(Clone, Default)]
pub(crate) struct ReactiveLogs {
    lines: Arc<Mutex<Vec<String>>>,
}

impl ReactiveLogs {
    fn new(lines: Arc<Mutex<Vec<String>>>) -> Self {
        Self { lines }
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
        self.lines.lock().unwrap().push(fields.text);
    }

    fn enter(&self, _span: &tracing::span::Id) {}

    fn exit(&self, _span: &tracing::span::Id) {}
}

pub(crate) struct AllFields {
    text: String,
}

impl tracing::field::Visit for AllFields {
    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        // 可选值按内层值记录，与 JSON 日志里的呈现一致。
        let value = format!("{value:?}");
        let value = value
            .strip_prefix("Some(")
            .and_then(|value| value.strip_suffix(')'))
            .unwrap_or(&value);
        if field.name() == "message" {
            self.text.push_str(&format!("{value} "));
        } else if field.name() == "session_id" || VALUE_FIELDS.contains(&field.name()) {
            // 会话标识是 UUID，用来在共用订阅器里筛出本用例的日志行；其余是计数、步骤或固定取值。
            self.text.push_str(&format!("{}={value} ", field.name()));
        } else {
            // 其余属性只记录字段名：值可能是自由文本，脱敏断言只看正文与错误。
            self.text.push_str(&format!("{:?}=… ", field.name()));
        }
    }
}

pub(crate) fn capturing_subscriber(lines: Arc<Mutex<Vec<String>>>) -> ReactiveLogs {
    ReactiveLogs::new(lines)
}

/// 发布一次手动压缩 hook，返回决策种类：`"continue"`、`"use_result"`、`"takeover_failed"`，
/// 或以错误结束时的 `"error"`。
pub(crate) async fn ask_manual(root: &Context, instructions: Option<&str>) -> &'static str {
    let decision = root
        .waterfall::<CompactManualRequestedEvent, _, _>(
            CompactManualRequestedArgs {
                operation_id: uuid::Uuid::new_v4().to_string(),
                deadline: std::time::Instant::now() + std::time::Duration::from_secs(300),
                cancellation: core_contracts::CancellationToken::new(),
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
        Ok(CompactManualRequestedDecision::TakeoverFailed { .. }) => "takeover_failed",
        Err(_) => "error",
    }
}
