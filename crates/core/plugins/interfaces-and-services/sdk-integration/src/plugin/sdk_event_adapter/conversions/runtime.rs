//! 领域事件信封的读侧转换：账本里 `agent-runtime/...` 的记录在这里翻成 SDK 帧。
//!
//! journal 保存的是信封（领域事件名＋业务载荷），不是对外格式；客户端读到
//! 这类记录时由本模块反序列化业务载荷、复用 wire 投影生成 SDK 帧。旧记录
//! （迁移前直接写入的 wire 名）不经过这里，由分发处保持原样输出。
//!
//! 投影无输出的记录（被跳过、结果未知的工具调用）以 [`SseOutputError::InvalidEnvelope`]
//! 返回，读取侧跳过这条记录：重试也不可能得到不同的结果。

use agent_runtime_contracts::execution_and_scheduling::{
    LoopOutcome, ToolResult, VisibilityStatus,
};
use agent_runtime_contracts::services::execution_and_scheduling::events as ev;
use core_contracts::sse_event::PublicEventEnvelope;
use core_wire::events::message::{
    EventMessageCreatedProperties, EventMessagePartDeltaProperties,
    EventMessagePartUpdatedProperties, LiveTokenProperties, LiveToolPhaseProperties, Part,
    ReasoningPart, ReasoningPartTime, ReasoningPartType, TextPart, TextPartTime, TextPartType,
    ToolPart, ToolPartType, ToolState, ToolStateCompleted, ToolStateCompletedStatus,
    ToolStateCompletedTime, ToolStateError, ToolStateErrorStatus, ToolStateErrorTime,
    ToolStateRunning, ToolStateRunningStatus, ToolStateRunningTime,
};
use core_wire::events::session::{
    EventQueuedCommandConsumedProperties, EventQueuedCommandSnapshotProperties,
    EventQueuedCommandSnapshotPropertiesQueueItem, EventSessionCompletedProperties,
    EventSessionCompletedPropertiesReason, EventSessionCompletedPropertiesReasonVariant1,
    EventSessionCompletedPropertiesReasonVariant2, EventSessionCompletedPropertiesReasonVariant3,
    EventSessionErrorProperties, EventSessionErrorPropertiesError,
    EventSessionErrorPropertiesResult, EventSessionIdleProperties,
    EventSessionStateChangedProperties, EventSessionStateChangedPropertiesState,
    MessageAbortedError, MessageAbortedErrorData, MessageAbortedErrorName, UnknownError,
    UnknownErrorData, UnknownErrorName,
};
use sdk_integration_contracts::services::sse_output::SseOutputError;
use serde::Deserialize;
use serde_json::{Map, Value};
use std::collections::BTreeMap;

use super::{AdaptedEvent, EventAdapter};

// 旧记录的 message.created 和 message.updated 也由本域处理。
pub(super) const ADAPTERS: &[(&str, EventAdapter)] = &[
    ("agent-runtime/loop.llm_chunk_received", llm_chunk_received),
    ("agent-runtime/loop.llm_block_received", llm_block_received),
    (
        "agent-runtime/loop.tool_call_completed",
        tool_call_completed,
    ),
    ("agent-runtime/loop.tool_call_progress", tool_call_progress),
    ("agent-runtime/loop.tool_file_edited", tool_file_edited),
    (
        "agent-runtime/loop.tool_file_watcher_updated",
        tool_file_watcher_updated,
    ),
    ("agent-runtime/loop.live_token", live_token),
    ("agent-runtime/loop.live_tool_phase", live_tool_phase),
    ("agent-runtime/agent.status_changed", status_changed),
    ("session.state_changed", status_changed),
    ("agent-runtime/agent.idle", agent_idle),
    ("session.idle", agent_idle),
    ("agent-runtime/agent.completed", session_completed),
    ("session.completed", session_completed),
    ("agent-runtime/agent.failed", session_error),
    ("session.error", session_error),
    ("agent-runtime/loop.llm_reply_started", reply_started),
    ("message.created", reply_started),
    ("agent-runtime/loop.llm_reply_completed", reply_completed),
    ("message.updated", reply_completed),
    ("agent-runtime/queue.snapshot", queue_snapshot),
    ("session.queued_command_snapshot", queue_snapshot),
    ("agent-runtime/queue.consumed", queue_consumed),
    ("session.queued_command_consumed", queue_consumed),
];

/// 反序列化业务载荷；失败说明记录损坏，跳过且不重试。
fn payload<P>(event: &PublicEventEnvelope) -> Result<P, SseOutputError>
where
    P: for<'de> Deserialize<'de>,
{
    serde_json::from_value(event.properties.clone()).map_err(|_| SseOutputError::InvalidEnvelope)
}

/// 信封时间戳换算成 Unix 纪元起的毫秒数；解析失败按 0 处理。
fn time_ms(event: &PublicEventEnvelope) -> f64 {
    time::OffsetDateTime::parse(
        &event.timestamp,
        &time::format_description::well_known::Rfc3339,
    )
    .map(|moment| moment.unix_timestamp() as f64 * 1000.0 + f64::from(moment.millisecond()))
    .unwrap_or_default()
}

/// `agent-runtime/loop.llm_chunk_received` → `message.part.delta`。
fn llm_chunk_received(event: &PublicEventEnvelope) -> Result<Option<AdaptedEvent>, SseOutputError> {
    let payload: ev::LlmChunkReceived = payload(event)?;
    AdaptedEvent::new(part_delta(&payload)).map(Some)
}

/// `agent-runtime/loop.llm_block_received` → `message.part.updated`。
fn llm_block_received(event: &PublicEventEnvelope) -> Result<Option<AdaptedEvent>, SseOutputError> {
    let payload: ev::LlmBlockReceived = payload(event)?;
    match part_updated(&payload, time_ms(event)) {
        Some(wire) => AdaptedEvent::new(wire).map(Some),
        None => Err(SseOutputError::InvalidEnvelope),
    }
}

/// `agent-runtime/loop.tool_call_completed` → `message.part.updated`；被跳过和
/// 结果未知没有对应的 wire 形态，跳过这条记录。
fn tool_call_completed(
    event: &PublicEventEnvelope,
) -> Result<Option<AdaptedEvent>, SseOutputError> {
    let payload: ev::ToolCallCompleted = payload(event)?;
    match tool_call_part_updated(&payload, time_ms(event)) {
        Some(wire) => AdaptedEvent::new(wire).map(Some),
        None => Err(SseOutputError::InvalidEnvelope),
    }
}

/// `agent-runtime/loop.tool_call_progress` → `session.next.tool.progress`。
fn tool_call_progress(event: &PublicEventEnvelope) -> Result<Option<AdaptedEvent>, SseOutputError> {
    let payload: ev::ToolCallProgress = payload(event)?;
    AdaptedEvent::new(tool_progress_properties(&payload, time_ms(event))).map(Some)
}

/// `agent-runtime/loop.tool_file_edited` → `file.edited`。
fn tool_file_edited(event: &PublicEventEnvelope) -> Result<Option<AdaptedEvent>, SseOutputError> {
    let payload: ev::ToolCallFileEdit = payload(event)?;
    AdaptedEvent::new(file_edited_properties(&payload)).map(Some)
}

/// `agent-runtime/loop.tool_file_watcher_updated` → `file.watcher.updated`。
fn tool_file_watcher_updated(
    event: &PublicEventEnvelope,
) -> Result<Option<AdaptedEvent>, SseOutputError> {
    let payload: ev::ToolCallFileEdit = payload(event)?;
    AdaptedEvent::new(file_watcher_updated_properties(&payload)).map(Some)
}

/// `agent-runtime/loop.live_token` → `message.part.delta` 的实时形态。
fn live_token(event: &PublicEventEnvelope) -> Result<Option<AdaptedEvent>, SseOutputError> {
    let payload: ev::LiveToken = payload(event)?;
    AdaptedEvent::new(LiveTokenProperties {
        text: payload.text,
        token_index: payload.token_index,
        legacy_turn_state_version: payload.turn_state_version,
        turn_id: payload.turn_id.to_string(),
        turn_state_version: payload.turn_state_version,
        attempt_id: payload.attempt_id,
        stream_sequence: payload.stream_sequence,
        occurred_at: event.timestamp.clone(),
    })
    .map(Some)
}

/// `agent-runtime/loop.live_tool_phase` → `message.part.updated` 的实时形态。
fn live_tool_phase(event: &PublicEventEnvelope) -> Result<Option<AdaptedEvent>, SseOutputError> {
    let payload: ev::LiveToolPhase = payload(event)?;
    AdaptedEvent::new(LiveToolPhaseProperties {
        operation: payload.operation,
        phase: payload.phase,
        turn_id: payload.turn_id.to_string(),
        turn_state_version: payload.turn_state_version,
        attempt_id: payload.attempt_id,
        stream_sequence: payload.stream_sequence,
        occurred_at: event.timestamp.clone(),
    })
    .map(Some)
}

// ---------- 迁移自 agent-runtime 旧闭包投影的第二批事件 ----------
//
// 状态、结算、回复认定与排队区事件按信封整只落账，读侧在这里翻成与旧闭包投影逐字段一致的
// SDK 帧。旧闭包时代的记录不带信封来源、载荷已是整形后的形状：下面的翻译函数先按来源
// 判别，非 agent-runtime 来源的记录交回直通，wire 输出不变。

/// 发布这批信封的插件来源；旧闭包记录的合成信封没有来源。
const AGENT_RUNTIME_SOURCE: &str = "agent-runtime";

/// 回复事件外层 meta 里携带父消息标识的标签；发布方在构造信封前取好放进标签。
const REPLY_PARENT_TAG: &str = "reply_parent";
/// 回复事件外层 meta 里标记这次尝试因运行中止而结束的标签。
const REPLY_ABORTED_TAG: &str = "reply_aborted";

/// 这条记录是否来自 agent-runtime 的信封路径；旧闭包时代的记录没有来源。
fn from_agent_runtime(event: &PublicEventEnvelope) -> bool {
    event.source.as_deref() == Some(AGENT_RUNTIME_SOURCE)
}

/// 从事件外层的 meta 标签里取父消息标识；发布方没有取到时不写标签。
fn reply_parent(event: &PublicEventEnvelope) -> Option<String> {
    event
        .meta
        .tags
        .as_ref()?
        .get(REPLY_PARENT_TAG)
        .cloned()
}

/// 这次回复是否因运行中止而结束；老记录没有标签时按普通失败读取。
fn reply_aborted(event: &PublicEventEnvelope) -> bool {
    event
        .meta
        .tags
        .as_ref()
        .and_then(|tags| tags.get(REPLY_ABORTED_TAG))
        .is_some_and(|value| value == "true")
}

/// `agent-runtime/agent.status_changed` → `session.state_changed`；忙碌对应 wire 里的 `running`。
fn status_changed(event: &PublicEventEnvelope) -> Result<Option<AdaptedEvent>, SseOutputError> {
    if !from_agent_runtime(event) {
        return Ok(None);
    }
    let payload: ev::AgentStatusChanged = payload(event)?;
    let state = match payload.status {
        VisibilityStatus::Idle => EventSessionStateChangedPropertiesState::Idle,
        VisibilityStatus::Busy => EventSessionStateChangedPropertiesState::Running,
        VisibilityStatus::RequiresAction => EventSessionStateChangedPropertiesState::RequiresAction,
    };
    AdaptedEvent::new(EventSessionStateChangedProperties {
        session_id: payload.identity.session_id.to_string(),
        state,
    })
    .map(Some)
}

/// `agent-runtime/agent.idle` → `session.idle`；运行时只在状态变为空闲时发布这条事件。
fn agent_idle(event: &PublicEventEnvelope) -> Result<Option<AdaptedEvent>, SseOutputError> {
    if !from_agent_runtime(event) {
        return Ok(None);
    }
    let payload: ev::AgentStatusChanged = payload(event)?;
    AdaptedEvent::new(EventSessionIdleProperties {
        session_id: payload.identity.session_id.to_string(),
        running_subagents: None,
    })
    .map(Some)
}

/// `agent-runtime/agent.completed` → `session.completed`。
///
/// 请求过中止或被中断按中止报告；否则失败按失败，其余按完成。
fn session_completed(event: &PublicEventEnvelope) -> Result<Option<AdaptedEvent>, SseOutputError> {
    if !from_agent_runtime(event) {
        return Ok(None);
    }
    let payload: ev::AgentCompleted = payload(event)?;
    let reason = if payload.abort_requested || payload.outcome == LoopOutcome::Interrupted {
        EventSessionCompletedPropertiesReason::Variant3(
            EventSessionCompletedPropertiesReasonVariant3::Aborted,
        )
    } else if payload.outcome == LoopOutcome::Failed {
        EventSessionCompletedPropertiesReason::Variant2(
            EventSessionCompletedPropertiesReasonVariant2::Failed,
        )
    } else {
        EventSessionCompletedPropertiesReason::Variant1(
            EventSessionCompletedPropertiesReasonVariant1::Completed,
        )
    };
    AdaptedEvent::new(EventSessionCompletedProperties {
        session_id: payload.identity.session_id.to_string(),
        prompt_id: payload.run_id.to_string(),
        reason,
        error: None,
    })
    .map(Some)
}

/// `agent-runtime/agent.failed` → `session.error`；运行时在运行没有成功结束时发布这条事件。
///
/// 成功结束的运行不发；错误取最后一条 Loop 错误，没有错误记录时取实例级故障，都没有时
/// 这条记录没有 wire 形态，读侧跳过（重试也不可能得到不同的结果）。途中出过、但已被
/// 响应式压缩恢复的错误不属于这里：运行结束没有成功才补这条事件。
fn session_error(event: &PublicEventEnvelope) -> Result<Option<AdaptedEvent>, SseOutputError> {
    // A historical model retry used the same SDK name as a terminal runtime error.
    if event.r#type == "session.error"
        && event.properties.get("kind").and_then(|v| v.as_str()) == Some("model_retry_scheduled")
    {
        return super::model::session_retry(event);
    }
    if !from_agent_runtime(event) {
        return Ok(None);
    }
    let payload: ev::AgentCompleted = payload(event)?;
    let properties = session_error_properties(&payload);
    let Some(properties) = properties else {
        return Err(SseOutputError::InvalidEnvelope);
    };
    AdaptedEvent::new(properties).map(Some)
}

/// 运行没有成功结束才发 `session.error`：显式中止按用户取消报告，其余情况取最后一个 Loop
/// 错误或实例级故障。没有错误可报告时返回 `None`。
fn session_error_properties(
    payload: &ev::AgentCompleted,
) -> Option<EventSessionErrorProperties> {
    if payload.outcome == LoopOutcome::Completed {
        return None;
    }
    let (error, result, field_final) = if payload.abort_requested {
        (
            EventSessionErrorPropertiesError::MessageAbortedError(MessageAbortedError {
                name: MessageAbortedErrorName::MessageAbortedError,
                error_code: Some("MessageAbortedError_001".into()),
                data: MessageAbortedErrorData {
                    message: "Request was aborted.".into(),
                },
            }),
            EventSessionErrorPropertiesResult::Aborted,
            None,
        )
    } else {
        (
            EventSessionErrorPropertiesError::UnknownError(unknown_session_error(payload)?),
            EventSessionErrorPropertiesResult::Error,
            Some(true),
        )
    };

    Some(EventSessionErrorProperties {
        session_id: Some(payload.identity.session_id.to_string()),
        error: Some(error),
        result: Some(result),
        retry: None,
        attempt: None,
        max_retries: None,
        field_final,
        retry_delay_ms: None,
    })
}

/// 取最后一条运行错误，错误列表为空时取实例级故障。
fn unknown_session_error(payload: &ev::AgentCompleted) -> Option<UnknownError> {
    let (error_code, message, reference) = if let Some(error) = payload.errors.last() {
        (
            format!("{:?}:{:?}", error.phase, error.reason),
            error.message.clone(),
            error.turn_id.as_ref().map(ToString::to_string),
        )
    } else if let Some(error) = &payload.instance_error {
        (format!("{error:?}"), error.to_string(), None)
    } else {
        return None;
    };
    Some(UnknownError {
        name: UnknownErrorName::UnknownError,
        error_code: Some(error_code),
        data: UnknownErrorData {
            message,
            field_ref: reference,
        },
    })
}

/// `agent-runtime/loop.llm_reply_started` → `message.created` 的 `info`：助手消息的头，正文为空。
///
/// 父消息是开始这一轮的用户输入或工具结果：发布方在构造信封前查好放进外层 meta 标签，
/// 没有父消息时 `parentID` 为 `null`。时间取信封时间戳，同一记录每次回放输出一致。
fn reply_started(event: &PublicEventEnvelope) -> Result<Option<AdaptedEvent>, SseOutputError> {
    if !from_agent_runtime(event) {
        return Ok(None);
    }
    let payload: ev::LlmReplyStarted = payload(event)?;
    let session_id = payload.session_id.to_string();
    let info = serde_json::json!({
        "id": payload.message_id,
        "sessionID": session_id,
        "role": "assistant",
        "time": { "created": time_ms(event) },
        "parentID": reply_parent(event),
        "providerID": payload.provider_id,
        "modelID": payload.model_id,
        "mode": if payload.mode.is_empty() { "normal" } else { payload.mode.as_str() },
    });
    // 没有父消息时旧帧保留 parentID: null，SDK 的可选字段会被省略。
    if info["parentID"].is_string() {
        return AdaptedEvent::new(EventMessageCreatedProperties {
            session_id,
            info: serde_json::from_value(info).map_err(|_| SseOutputError::ConversionFailed)?,
        })
        .map(Some);
    }
    let properties = serde_json::json!({ "sessionID": session_id, "info": info });
    Ok(Some(AdaptedEvent::from_parts(
        "message.created",
        properties,
    )))
}

/// `agent-runtime/loop.llm_reply_completed` → 回复被放弃或失败时的 `message.updated`。
///
/// 这条尝试对外认定过，按它认定时的消息标识收尾，`finish` 为失败并带原因，客户端据此
/// 结束这条助手消息。成功结束时没有这条通知：读侧跳过记录。
fn reply_completed(event: &PublicEventEnvelope) -> Result<Option<AdaptedEvent>, SseOutputError> {
    if !from_agent_runtime(event) {
        return Ok(None);
    }
    let payload: ev::LlmReplyCompleted = payload(event)?;
    let error = if reply_aborted(event) && payload.outcome != ev::LlmReplyOutcome::Completed {
        serde_json::json!({
            "message": "Request was aborted.",
            "code": "MessageAbortedError_001",
        })
    } else {
        let message = match &payload.outcome {
            ev::LlmReplyOutcome::Completed => return Err(SseOutputError::InvalidEnvelope),
            ev::LlmReplyOutcome::Abandoned { reason } => reason.clone(),
            ev::LlmReplyOutcome::Failed { error } => error.clone(),
        };
        serde_json::json!({ "message": message })
    };
    let session_id = payload.session_id.to_string();
    let info = serde_json::json!({
        "id": payload.message_id,
        "sessionID": session_id,
        "role": "assistant",
        "time": { "created": payload.created_at_ms, "completed": time_ms(event) },
        "parentID": reply_parent(event),
        "providerID": payload.provider_id,
        "modelID": payload.model_id,
        "mode": if payload.mode.is_empty() { "normal" } else { payload.mode.as_str() },
        "finish": "failed",
        "error": error,
    });
    let properties = serde_json::json!({ "sessionID": session_id, "info": info });
    Ok(Some(AdaptedEvent::from_parts(
        "message.updated",
        properties,
    )))
}

/// `agent-runtime/queue.snapshot` → `session.queued_command_snapshot`：排队区全量快照，按受理顺序。
///
/// 运行时只有一种输入类型，`inputType` 固定为 `prompt`；时间单位是 Unix 毫秒。
fn queue_snapshot(event: &PublicEventEnvelope) -> Result<Option<AdaptedEvent>, SseOutputError> {
    if !from_agent_runtime(event) {
        return Ok(None);
    }
    let source = event
        .properties
        .as_object()
        .ok_or(SseOutputError::InvalidEnvelope)?;
    let session_id = text(source, "session_id")?;
    let queue = source
        .get("queue")
        .and_then(Value::as_array)
        .ok_or(SseOutputError::InvalidEnvelope)?
        .iter()
        .map(|item| {
            let item = item.as_object().ok_or(SseOutputError::InvalidEnvelope)?;
            Ok(EventQueuedCommandSnapshotPropertiesQueueItem {
                command_uuid: text(item, "submission_id")?.to_owned(),
                text: text(item, "text")?.to_owned(),
                input_type: "prompt".to_owned(),
                queued_at: item
                    .get("queued_at_ms")
                    .and_then(Value::as_u64)
                    .ok_or(SseOutputError::InvalidEnvelope)? as f64,
            })
        })
        .collect::<Result<Vec<_>, SseOutputError>>()?;
    AdaptedEvent::new(EventQueuedCommandSnapshotProperties {
        session_id: session_id.to_owned(),
        queue,
    })
    .map(Some)
}

/// `agent-runtime/queue.consumed` → `session.queued_command_consumed`：一次出队取走的条目。
fn queue_consumed(event: &PublicEventEnvelope) -> Result<Option<AdaptedEvent>, SseOutputError> {
    if !from_agent_runtime(event) {
        return Ok(None);
    }
    let source: &Map<String, Value> = event
        .properties
        .as_object()
        .ok_or(SseOutputError::InvalidEnvelope)?;
    let session_id = text(source, "session_id")?;
    let items = source
        .get("items")
        .and_then(Value::as_array)
        .ok_or(SseOutputError::InvalidEnvelope)?;
    let mut command_uuids = Vec::with_capacity(items.len());
    let mut texts = Vec::with_capacity(items.len());
    let mut queued_ats = Vec::with_capacity(items.len());
    for item in items {
        let item = item.as_object().ok_or(SseOutputError::InvalidEnvelope)?;
        command_uuids.push(text(item, "submission_id")?.to_owned());
        texts.push(text(item, "text")?.to_owned());
        queued_ats.push(
            item.get("queued_at_ms")
                .and_then(Value::as_u64)
                .ok_or(SseOutputError::InvalidEnvelope)? as f64,
        );
    }
    AdaptedEvent::new(EventQueuedCommandConsumedProperties {
        session_id: session_id.to_owned(),
        command_uuids,
        texts,
        queued_ats,
    })
    .map(Some)
}

/// 业务载荷里的字符串字段；缺失说明记录损坏。
fn text<'a>(source: &'a Map<String, Value>, key: &str) -> Result<&'a str, SseOutputError> {
    source
        .get(key)
        .and_then(Value::as_str)
        .ok_or(SseOutputError::InvalidEnvelope)
}


/// `message.part.updated` 的载荷：内容块的完整状态。
fn part_updated(
    payload: &ev::LlmBlockReceived,
    time_ms: f64,
) -> Option<EventMessagePartUpdatedProperties> {
    Some(EventMessagePartUpdatedProperties {
        session_id: payload.session_id.to_string(),
        part: wire_part(&payload.session_id.to_string(), &payload.block)?,
        time: time_ms,
        task_id: None,
        agent_id: None,
        background_query: None,
    })
}

/// `message.part.delta` 的载荷：内容块的一小块。
fn part_delta(payload: &ev::LlmChunkReceived) -> EventMessagePartDeltaProperties {
    EventMessagePartDeltaProperties {
        session_id: payload.session_id.to_string(),
        message_id: payload.message_id.clone(),
        part_id: payload.part_id.clone(),
        field: match payload.field {
            ev::LlmChunkField::Text => "text",
            ev::LlmChunkField::Thinking => "thinking",
            ev::LlmChunkField::ToolInput => "tool_input",
        }
        .to_owned(),
        delta: payload.chunk.clone(),
        display_delta: payload.display_delta.clone(),
        agent_id: None,
        background_query: None,
    }
}

/// 工具调用结束后的 `message.part.updated`：被跳过和结果未知时不发布。
///
/// `Completed` 不等于成功：`is_error` 是工具自己判定的业务错误（例如命令以非零
/// 退出码结束），这类结果按出错状态发布，与写入会话和模型历史时的判定一致。
fn tool_call_part_updated(
    payload: &ev::ToolCallCompleted,
    time_ms: f64,
) -> Option<EventMessagePartUpdatedProperties> {
    let state = match &payload.result {
        ToolResult::Completed(output) if output.is_error => tool_error(payload, &output.content),
        ToolResult::Completed(output) => ToolState::Completed(ToolStateCompleted {
            status: ToolStateCompletedStatus::Completed,
            input: tool_input(&payload.input),
            output: output.content.clone(),
            title: String::new(),
            metadata: BTreeMap::new(),
            time: ToolStateCompletedTime {
                start: payload.block.started_at_ms as f64,
                end: payload.ended_at_ms as f64,
                compacted: None,
            },
            attachments: None,
        }),
        ToolResult::Cancelled => tool_error(payload, "operation was cancelled"),
        ToolResult::Failed { detail, .. } => tool_error(payload, detail),
        ToolResult::Rejected { reason, .. } => tool_error(payload, reason),
        ToolResult::Skipped | ToolResult::OutcomeUnknown => return None,
    };
    Some(EventMessagePartUpdatedProperties {
        session_id: payload.session_id.to_string(),
        part: Part::ToolPart(ToolPart {
            id: payload.block.part_id.clone(),
            session_id: payload.session_id.to_string(),
            message_id: payload.block.message_id.clone(),
            field_type: ToolPartType::Tool,
            call_id: payload.call_id.clone(),
            tool: payload.tool.clone(),
            state,
            metadata: None,
        }),
        time: time_ms,
        task_id: None,
        agent_id: None,
        background_query: None,
    })
}

fn tool_error(payload: &ev::ToolCallCompleted, error: &str) -> ToolState {
    ToolState::Error(ToolStateError {
        status: ToolStateErrorStatus::Error,
        input: tool_input(&payload.input),
        error: error.to_owned(),
        metadata: None,
        time: ToolStateErrorTime {
            start: payload.block.started_at_ms as f64,
            end: payload.ended_at_ms as f64,
        },
    })
}

/// 领域内容块到 wire 内容块；时间单位是 Unix 纪元起的毫秒数。
fn wire_part(session_id: &str, block: &ev::LlmBlock) -> Option<Part> {
    let start = block.started_at_ms as f64;
    let end = block.ended_at_ms.map(|ms| ms as f64);
    let id = block.part_id.clone();
    let message_id = block.message_id.clone();
    match &block.content {
        ev::LlmBlockContent::Text { text } => Some(Part::TextPart(TextPart {
            id,
            session_id: session_id.to_owned(),
            message_id,
            field_type: TextPartType::Text,
            text: text.clone(),
            synthetic: None,
            ignored: None,
            time: Some(TextPartTime { start, end }),
            metadata: None,
        })),
        ev::LlmBlockContent::Reasoning { text, signature } => {
            Some(Part::ReasoningPart(ReasoningPart {
                id,
                session_id: session_id.to_owned(),
                message_id,
                field_type: ReasoningPartType::Reasoning,
                text: text.clone(),
                metadata: signature.as_ref().map(|signature| {
                    BTreeMap::from([("signature".to_owned(), Value::String(signature.clone()))])
                }),
                time: ReasoningPartTime { start, end },
            }))
        }
        ev::LlmBlockContent::Tool {
            call_id,
            tool,
            input,
        } => Some(Part::ToolPart(ToolPart {
            id,
            session_id: session_id.to_owned(),
            message_id,
            field_type: ToolPartType::Tool,
            call_id: call_id.clone(),
            tool: tool.clone(),
            state: ToolState::Running(ToolStateRunning {
                status: ToolStateRunningStatus::Running,
                input: tool_input(input),
                title: None,
                metadata: None,
                time: ToolStateRunningTime { start },
                elapsed_since_last_activity_ms: None,
            }),
            metadata: None,
        })),
    }
}

/// 工具入参转换成 wire 的键值表；参数不是对象时给出空表。
fn tool_input(input: &Value) -> BTreeMap<String, Value> {
    match input {
        Value::Object(fields) => fields
            .iter()
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect(),
        _ => BTreeMap::new(),
    }
}

/// 工具进度的 wire 载荷（`session.next.tool.progress`）。
fn tool_progress_properties(
    event: &ev::ToolCallProgress,
    time_ms: f64,
) -> core_wire::events::session::EventSessionNextToolProgressProperties {
    core_wire::events::session::EventSessionNextToolProgressProperties {
        timestamp: time_ms,
        session_id: event.session_id.to_string(),
        message_id: event.message_id.clone(),
        call_id: event.call_id.clone(),
        output: event.output.clone(),
        full_output: event.full_output.clone(),
        elapsed_time: event.elapsed_time,
        line_count: event.line_count as f64,
        byte_count: event.byte_count as f64,
    }
}

/// 文件变更的工具视角 wire 载荷（`file.edited`）。
fn file_edited_properties(
    event: &ev::ToolCallFileEdit,
) -> core_wire::events::file::EventFileEditedProperties {
    core_wire::events::file::EventFileEditedProperties {
        session_id: Some(event.session_id.to_string()),
        file: event.path.clone(),
        tool: Some(event.tool_name.clone()),
        path: Some(event.path.clone()),
    }
}

/// 文件变更的文件系统视角 wire 载荷（`file.watcher.updated`）。
fn file_watcher_updated_properties(
    event: &ev::ToolCallFileEdit,
) -> core_wire::events::file::EventFileWatcherUpdatedProperties {
    core_wire::events::file::EventFileWatcherUpdatedProperties {
        session_id: Some(event.session_id.to_string()),
        file: event.path.clone(),
        event: match event.operation {
            ev::FileEditOperation::Add => {
                core_wire::events::file::EventFileWatcherUpdatedPropertiesEvent::Add
            }
            ev::FileEditOperation::Change => {
                core_wire::events::file::EventFileWatcherUpdatedPropertiesEvent::Change
            }
        },
    }
}

#[cfg(test)]
#[path = "../../../../tests/unit/plugin/sdk_event_adapter/conversions/runtime.rs"]
mod tests;
