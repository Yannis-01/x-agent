//! 领域事件信封的读侧转换：账本里 `agent-runtime/...` 的记录在这里翻成 SDK 帧。
//!
//! journal 保存的是信封（领域事件名＋业务载荷），不是对外格式；客户端读到
//! 这类记录时由本模块反序列化业务载荷、复用 wire 投影生成 SDK 帧。旧记录
//! （迁移前直接写入的 wire 名）不经过这里，由分发处保持原样输出。
//!
//! 投影无输出的记录（被跳过、结果未知的工具调用）以 [`SseOutputError::InvalidEnvelope`]
//! 返回，读取侧跳过这条记录：重试也不可能得到不同的结果。

use agent_runtime_contracts::execution_and_scheduling::ToolResult;
use agent_runtime_contracts::services::execution_and_scheduling::events as ev;
use core_contracts::sse_event::PublicEventEnvelope;
use core_runtime_services::runtime_public_events::{
    HookExecutionFact, HookOutputFact, RuntimePublicEvent,
};
use core_wire::events::message::{
    EventMessagePartDeltaProperties, EventMessagePartUpdatedProperties, LiveTokenProperties,
    LiveToolPhaseProperties, Part, ReasoningPart, ReasoningPartTime, ReasoningPartType, TextPart,
    TextPartTime, TextPartType, ToolPart, ToolPartType, ToolState, ToolStateCompleted,
    ToolStateCompletedStatus, ToolStateCompletedTime, ToolStateError, ToolStateErrorStatus,
    ToolStateErrorTime, ToolStateRunning, ToolStateRunningStatus, ToolStateRunningTime,
};
use sdk_integration_contracts::services::sse_output::SseOutputError;
use serde::Deserialize;
use serde_json::Value;
use std::collections::BTreeMap;

use super::AdaptedEvent;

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
pub(super) fn llm_chunk_received(
    event: &PublicEventEnvelope,
) -> Result<Option<AdaptedEvent>, SseOutputError> {
    let payload: ev::LlmChunkReceived = payload(event)?;
    AdaptedEvent::new(part_delta(&payload)).map(Some)
}

/// `agent-runtime/loop.llm_block_received` → `message.part.updated`。
pub(super) fn llm_block_received(
    event: &PublicEventEnvelope,
) -> Result<Option<AdaptedEvent>, SseOutputError> {
    let payload: ev::LlmBlockReceived = payload(event)?;
    match part_updated(&payload, time_ms(event)) {
        Some(wire) => AdaptedEvent::new(wire).map(Some),
        None => Err(SseOutputError::InvalidEnvelope),
    }
}

/// `agent-runtime/loop.tool_call_completed` → `message.part.updated`；被跳过和
/// 结果未知没有对应的 wire 形态，跳过这条记录。
pub(super) fn tool_call_completed(
    event: &PublicEventEnvelope,
) -> Result<Option<AdaptedEvent>, SseOutputError> {
    let payload: ev::ToolCallCompleted = payload(event)?;
    match tool_call_part_updated(&payload, time_ms(event)) {
        Some(wire) => AdaptedEvent::new(wire).map(Some),
        None => Err(SseOutputError::InvalidEnvelope),
    }
}

/// `agent-runtime/loop.tool_call_progress` → `session.next.tool.progress`。
pub(super) fn tool_call_progress(
    event: &PublicEventEnvelope,
) -> Result<Option<AdaptedEvent>, SseOutputError> {
    let payload: ev::ToolCallProgress = payload(event)?;
    AdaptedEvent::new(tool_progress_properties(&payload, time_ms(event))).map(Some)
}

/// `agent-runtime/loop.tool_file_edited` → `file.edited`。
pub(super) fn tool_file_edited(
    event: &PublicEventEnvelope,
) -> Result<Option<AdaptedEvent>, SseOutputError> {
    let payload: ev::ToolCallFileEdit = payload(event)?;
    AdaptedEvent::new(file_edited_properties(&payload)).map(Some)
}

/// `agent-runtime/loop.tool_file_watcher_updated` → `file.watcher.updated`。
pub(super) fn tool_file_watcher_updated(
    event: &PublicEventEnvelope,
) -> Result<Option<AdaptedEvent>, SseOutputError> {
    let payload: ev::ToolCallFileEdit = payload(event)?;
    AdaptedEvent::new(file_watcher_updated_properties(&payload)).map(Some)
}

/// `agent-runtime/loop.live_token` → `message.part.delta` 的实时形态。
pub(super) fn live_token(
    event: &PublicEventEnvelope,
) -> Result<Option<AdaptedEvent>, SseOutputError> {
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
pub(super) fn live_tool_phase(
    event: &PublicEventEnvelope,
) -> Result<Option<AdaptedEvent>, SseOutputError> {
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

/// `RuntimePublicEvent::HookExecution` → `session.hook_execution`。
pub(super) fn hook_execution(event: &HookExecutionFact) -> Result<AdaptedEvent, SseOutputError> {
    AdaptedEvent::new(
        core_wire::events::session::EventSessionHookExecutionProperties {
            session_id: event.session_id.as_ref().map(|s| s.to_string()),
            hook_id: event.hook_id.clone(),
            hook_name: event.hook_name.clone(),
            hook_event: event.hook_event.clone(),
            event_type: event.event_type.clone(),
            output: event.output.clone(),
            stdout: event.stdout.clone(),
            stderr: event.stderr.clone(),
            exit_code: event.exit_code.map(|c| c as f64),
            outcome: event.outcome.clone(),
        },
    )
}

/// `RuntimePublicEvent::HookOutput` → `session.hook_output`。
pub(super) fn hook_output(event: &HookOutputFact) -> Result<AdaptedEvent, SseOutputError> {
    AdaptedEvent::new(
        core_wire::events::session::EventSessionHookOutputProperties {
            session_id: event.session_id.as_ref().map(|s| s.to_string()),
            source: event.source.clone(),
            output: event.output.clone(),
            succeeded: event.succeeded,
            command: event.command.clone(),
            blocked: event.blocked,
        },
    )
}

/// 把运行时公开事实投影成 SSE 事件追加输入。
pub fn project_public_event(
    event: &RuntimePublicEvent,
) -> Result<
    Option<core_contracts::sse_event::EventAppendInput>,
    core_contracts::sse_event::EventAppendError,
> {
    let session_id = match event {
        RuntimePublicEvent::HookExecution(event) => {
            event.session_id.as_ref().map(|s| s.to_string())
        }
        RuntimePublicEvent::HookOutput(event) => event.session_id.as_ref().map(|s| s.to_string()),
    }
    .unwrap_or_default();
    let adapted = match event {
        RuntimePublicEvent::HookExecution(event) => hook_execution(event),
        RuntimePublicEvent::HookOutput(event) => hook_output(event),
    }
    .map_err(|_| core_contracts::sse_event::EventAppendError::InvalidContext)?;
    let (event_type, properties) = adapted.into_parts();
    Ok(Some(core_contracts::sse_event::EventAppendInput::new(
        event_type,
        Some(session_id),
        properties,
    )))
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
