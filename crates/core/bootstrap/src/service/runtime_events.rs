//! agent-runtime 的领域事件到对外 wire 结构的转换。
//!
//! agent-runtime 只发布领域事件；对外事件的名称和载荷在这里生成。全部是不依赖总线状态的
//! 纯函数，`startup.rs` 只负责注册映射。

use agent_runtime_contracts::execution_and_scheduling::{
    LoopOutcome, ToolResult, VisibilityStatus,
};
use agent_runtime_contracts::services::execution_and_scheduling::events as ev;
use codeagent_plugin_agent_runtime::{QueueConsumed, QueueSnapshot};
use core_wire::events::message::{
    EventMessagePartDeltaProperties, EventMessagePartUpdatedProperties, Part, ReasoningPart,
    ReasoningPartTime, ReasoningPartType, TextPart, TextPartTime, TextPartType, ToolPart,
    ToolPartType, ToolState, ToolStateCompleted, ToolStateCompletedStatus, ToolStateCompletedTime,
    ToolStateError, ToolStateErrorStatus, ToolStateErrorTime, ToolStateRunning,
    ToolStateRunningStatus, ToolStateRunningTime,
};
use core_wire::events::session::{
    EventQueuedCommandConsumedProperties, EventQueuedCommandSnapshotProperties,
    EventQueuedCommandSnapshotPropertiesQueueItem, EventSessionCompletedProperties,
    EventSessionCompletedPropertiesReason, EventSessionCompletedPropertiesReasonVariant1,
    EventSessionCompletedPropertiesReasonVariant2, EventSessionCompletedPropertiesReasonVariant3,
    EventSessionErrorProperties, EventSessionErrorPropertiesError,
    EventSessionErrorPropertiesResult, EventSessionIdleProperties,
    EventSessionStateChangedProperties, EventSessionStateChangedPropertiesState, UnknownError,
    UnknownErrorData, UnknownErrorName,
};
use serde_json::Value;
use std::collections::BTreeMap;

/// 对外状态：忙碌对应 wire 里的 `running`。
pub(crate) fn session_state_changed(
    payload: &ev::AgentStatusChanged,
) -> EventSessionStateChangedProperties {
    let state = match payload.status {
        VisibilityStatus::Idle => EventSessionStateChangedPropertiesState::Idle,
        VisibilityStatus::Busy => EventSessionStateChangedPropertiesState::Running,
        VisibilityStatus::RequiresAction => EventSessionStateChangedPropertiesState::RequiresAction,
    };
    EventSessionStateChangedProperties {
        session_id: payload.identity.session_id.to_string(),
        state,
    }
}

/// 新状态是空闲时才有 `session.idle`。
pub(crate) fn session_idle(payload: &ev::AgentStatusChanged) -> Option<EventSessionIdleProperties> {
    (payload.status == VisibilityStatus::Idle).then(|| EventSessionIdleProperties {
        session_id: payload.identity.session_id.to_string(),
        running_subagents: None,
    })
}

/// 请求过中止或被中断按中止报告；否则失败按失败，其余按完成。
pub(crate) fn session_completed(payload: &ev::AgentCompleted) -> EventSessionCompletedProperties {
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
    EventSessionCompletedProperties {
        session_id: payload.identity.session_id.to_string(),
        prompt_id: payload.run_id.to_string(),
        reason,
        error: None,
    }
}

/// 有错误信息才发 `session.error`：优先取最后一个 Loop 错误，没有时取实例级故障。
pub(crate) fn session_error(payload: &ev::AgentCompleted) -> Option<EventSessionErrorProperties> {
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
    Some(EventSessionErrorProperties {
        session_id: Some(payload.identity.session_id.to_string()),
        error: Some(EventSessionErrorPropertiesError::UnknownError(
            UnknownError {
                name: UnknownErrorName::UnknownError,
                error_code: Some(error_code),
                data: UnknownErrorData {
                    message,
                    field_ref: reference,
                },
            },
        )),
        // 与改造前运行时发布的载荷一致：这是终态错误，不重试。
        result: Some(EventSessionErrorPropertiesResult::Error),
        retry: None,
        attempt: None,
        max_retries: None,
        field_final: Some(true),
        retry_delay_ms: None,
    })
}

/// `session.queued_command_snapshot`：排队区全量快照，按受理顺序排列。
///
/// 运行时只有一种输入类型，`inputType` 固定为 `prompt`；时间单位是 Unix 毫秒。
pub(crate) fn queued_command_snapshot(
    payload: &QueueSnapshot,
) -> EventQueuedCommandSnapshotProperties {
    EventQueuedCommandSnapshotProperties {
        session_id: payload.session_id.clone(),
        queue: payload
            .queue
            .iter()
            .map(|item| EventQueuedCommandSnapshotPropertiesQueueItem {
                command_uuid: item.submission_id.clone(),
                text: item.text.clone(),
                input_type: "prompt".to_owned(),
                queued_at: item.queued_at_ms as f64,
            })
            .collect(),
    }
}

/// `session.queued_command_consumed`：一次出队取走的条目，三个数组按位对应。
pub(crate) fn queued_command_consumed(
    payload: &QueueConsumed,
) -> EventQueuedCommandConsumedProperties {
    EventQueuedCommandConsumedProperties {
        session_id: payload.session_id.clone(),
        command_uuids: payload
            .items
            .iter()
            .map(|item| item.submission_id.clone())
            .collect(),
        texts: payload.items.iter().map(|item| item.text.clone()).collect(),
        queued_ats: payload
            .items
            .iter()
            .map(|item| item.queued_at_ms as f64)
            .collect(),
    }
}

/// `message.created` 的 `info`：助手消息的头，正文为空。
pub(crate) fn reply_started_info(payload: &ev::LlmReplyStarted, parent_id: Option<&str>) -> Value {
    serde_json::json!({
        "id": payload.message_id,
        "sessionID": payload.session_id,
        "role": "assistant",
        "time": { "created": now_ms() },
        "parentID": parent_id,
        "providerID": payload.provider_id,
        "modelID": payload.model_id,
        "mode": if payload.mode.is_empty() { "normal" } else { payload.mode.as_str() },
    })
}

/// 回复被放弃或失败时 `message.updated` 的 `info`；成功结束时没有这条通知。
pub(crate) fn reply_failed_info(
    payload: &ev::LlmReplyCompleted,
    parent_id: Option<&str>,
) -> Option<Value> {
    let error = match &payload.outcome {
        ev::LlmReplyOutcome::Completed => return None,
        ev::LlmReplyOutcome::Abandoned { reason } => reason.clone(),
        ev::LlmReplyOutcome::Failed { error } => error.clone(),
    };
    Some(serde_json::json!({
        "id": payload.message_id,
        "sessionID": payload.session_id,
        "role": "assistant",
        "time": { "created": payload.created_at_ms, "completed": now_ms() },
        "parentID": parent_id,
        "providerID": payload.provider_id,
        "modelID": payload.model_id,
        "mode": if payload.mode.is_empty() { "normal" } else { payload.mode.as_str() },
        "finish": "failed",
        "error": { "message": error },
    }))
}

/// `message.part.updated` 的载荷：内容块的完整状态。
pub(crate) fn part_updated(
    payload: &ev::LlmBlockReceived,
) -> Option<EventMessagePartUpdatedProperties> {
    Some(EventMessagePartUpdatedProperties {
        session_id: payload.session_id.to_string(),
        part: wire_part(&payload.session_id.to_string(), &payload.block)?,
        time: now_ms() as f64,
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
        display_delta: None,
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
        time: now_ms() as f64,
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

/// 当前时间，Unix 纪元起的毫秒数。
fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|passed| u64::try_from(passed.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}

// 公开协议转换留在宿主，运行时通过端口取得投影后在原执行 Scope 中同步保存。
pub(super) fn project_public_event(
    event: &core_runtime_services::runtime_public_events::RuntimePublicEvent,
) -> Result<
    Option<core_contracts::sse_event::EventAppendInput>,
    core_contracts::sse_event::EventAppendError,
> {
    use core_runtime_services::runtime_public_events::RuntimePublicEvent;
    let (event_type, session_id, payload) = match event {
        RuntimePublicEvent::Block(event) => {
            let Some(properties) = part_updated(event) else {
                return Ok(None);
            };
            (
                "message.part.updated",
                event.session_id.to_string(),
                serde_json::to_value(properties),
            )
        }
        RuntimePublicEvent::Chunk(event) => (
            "message.part.delta",
            event.session_id.to_string(),
            serde_json::to_value(part_delta(event)),
        ),
        RuntimePublicEvent::ToolCompleted(event) => {
            let Some(properties) = tool_call_part_updated(event) else {
                return Ok(None);
            };
            (
                "message.part.updated",
                event.session_id.to_string(),
                serde_json::to_value(properties),
            )
        }
        RuntimePublicEvent::ToolProgress(event) => (
            "session.next.tool.progress",
            event.session_id.to_string(),
            serde_json::to_value(
                core_wire::events::session::EventSessionNextToolProgressProperties {
                    timestamp: now_ms() as f64,
                    session_id: event.session_id.to_string(),
                    message_id: event.message_id.clone(),
                    call_id: event.call_id.clone(),
                    output: event.output.clone(),
                    full_output: event.full_output.clone(),
                    elapsed_time: event.elapsed_time,
                    line_count: event.line_count as f64,
                    byte_count: event.byte_count as f64,
                },
            ),
        ),
        RuntimePublicEvent::FileEdited(event) => (
            "file.edited",
            event.session_id.to_string(),
            serde_json::to_value(core_wire::events::file::EventFileEditedProperties {
                session_id: Some(event.session_id.to_string()),
                file: event.path.clone(),
                tool: Some(event.tool_name.clone()),
                path: Some(event.path.clone()),
            }),
        ),
        RuntimePublicEvent::FileWatcherUpdated(event) => (
            "file.watcher.updated",
            event.session_id.to_string(),
            serde_json::to_value(core_wire::events::file::EventFileWatcherUpdatedProperties {
                session_id: Some(event.session_id.to_string()),
                file: event.path.clone(),
                event: match event.operation {
                    core_runtime_services::runtime_public_events::FileEditOperation::Add => {
                        core_wire::events::file::EventFileWatcherUpdatedPropertiesEvent::Add
                    }
                    core_runtime_services::runtime_public_events::FileEditOperation::Change => {
                        core_wire::events::file::EventFileWatcherUpdatedPropertiesEvent::Change
                    }
                },
            }),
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

#[cfg(test)]
#[path = "../../tests/unit/service/runtime_events/tests.rs"]
mod tests;
