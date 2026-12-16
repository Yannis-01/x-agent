//! agent-runtime 领域信封到对外 wire 结构的读侧转换。
//!
//! 账本保存的是信封（领域事件名＋业务载荷）；这里的函数把业务载荷翻译成
//! wire 结构，只读侧调用。时间字段一律取信封时间戳，不取当前时间，保证
//! 同一条记录每次回放的输出一致。

use agent_runtime_contracts::execution_and_scheduling::ToolResult;
use agent_runtime_contracts::services::execution_and_scheduling::events as ev;
use core_wire::events::message::{
    EventMessagePartDeltaProperties, EventMessagePartUpdatedProperties, Part, ReasoningPart,
    ReasoningPartTime, ReasoningPartType, TextPart, TextPartTime, TextPartType, ToolPart,
    ToolPartType, ToolState, ToolStateCompleted, ToolStateCompletedStatus, ToolStateCompletedTime,
    ToolStateError, ToolStateErrorStatus, ToolStateErrorTime, ToolStateRunning,
    ToolStateRunningStatus, ToolStateRunningTime,
};
use serde_json::Value;
use std::collections::BTreeMap;

/// `message.part.updated` 的载荷：内容块的完整状态。
pub(crate) fn part_updated(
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
pub(crate) fn part_delta(payload: &ev::LlmChunkReceived) -> EventMessagePartDeltaProperties {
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
pub(crate) fn tool_call_part_updated(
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

pub fn project_public_event(
    event: &core_runtime_services::runtime_public_events::RuntimePublicEvent,
) -> Result<
    Option<core_contracts::sse_event::EventAppendInput>,
    core_contracts::sse_event::EventAppendError,
> {
    use core_runtime_services::runtime_public_events::RuntimePublicEvent;
    let (event_type, session_id, payload) = match event {
        RuntimePublicEvent::HookExecution(event) => (
            "session.hook_execution",
            event
                .session_id
                .as_ref()
                .map(|s| s.to_string())
                .unwrap_or_default(),
            serde_json::to_value(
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
            ),
        ),
        RuntimePublicEvent::HookOutput(event) => (
            "session.hook_output",
            event
                .session_id
                .as_ref()
                .map(|s| s.to_string())
                .unwrap_or_default(),
            serde_json::to_value(
                core_wire::events::session::EventSessionHookOutputProperties {
                    session_id: event.session_id.as_ref().map(|s| s.to_string()),
                    source: event.source.clone(),
                    output: event.output.clone(),
                    succeeded: event.succeeded,
                    command: event.command.clone(),
                    blocked: event.blocked,
                },
            ),
        ),
    };
    let payload =
        payload.map_err(|_| core_contracts::sse_event::EventAppendError::InvalidContext)?;
    Ok(Some(core_contracts::sse_event::EventAppendInput::new(
        event_type,
        Some(session_id),
        payload,
    )))
}


/// 工具进度的 wire 载荷（`session.next.tool.progress`）。
pub(crate) fn tool_progress_properties(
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
pub(crate) fn file_edited_properties(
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
pub(crate) fn file_watcher_updated_properties(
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

/// 模型实时文本分片的 wire 载荷（`message.part.delta` 的实时形态）。
///
/// 属性与既有实时流逐字段一致：接收端按 `streamSequence` 识别缺口；时间取信封
/// 时间戳，回放输出保持一致。
pub(crate) fn live_token_properties(event: &ev::LiveToken, occurred_at: &str) -> serde_json::Value {
    serde_json::json!({
        "text": event.text,
        "token_index": event.token_index,
        "turn_state_version": event.turn_state_version,
        "turnID": event.turn_id.as_str(),
        "turnStateVersion": event.turn_state_version,
        "attemptID": event.attempt_id,
        "streamSequence": event.stream_sequence,
        "occurredAt": occurred_at,
    })
}

/// 工具执行阶段实时信号的 wire 载荷（`message.part.updated` 的实时形态）。
pub(crate) fn live_tool_phase_properties(
    event: &ev::LiveToolPhase,
    occurred_at: &str,
) -> serde_json::Value {
    serde_json::json!({
        "operation": event.operation,
        "phase": event.phase,
        "turnID": event.turn_id.as_str(),
        "turnStateVersion": event.turn_state_version,
        "attemptID": event.attempt_id,
        "streamSequence": event.stream_sequence,
        "occurredAt": occurred_at,
    })
}

#[cfg(test)]
#[path = "../../../tests/unit/plugin/sdk_event_adapter/runtime_projection.rs"]
mod tests;
