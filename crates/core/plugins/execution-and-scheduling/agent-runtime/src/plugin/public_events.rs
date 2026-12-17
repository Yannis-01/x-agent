//! Agent Runtime 发布的领域事件的公开投影。
//!
//! 运行时只发布领域事实；这里生成 `session.state_changed` / `session.idle` /
//! `session.completed` / `session.error`、回复认定与排队区通知。助手回复的父消息来自本
//! 代次对会话消息事件的观察，不依赖会话存储。

use agent_runtime_contracts::execution_and_scheduling::{LoopOutcome, VisibilityStatus};
use agent_runtime_contracts::services::execution_and_scheduling::events as ev;
use context_management_contracts::session::service::MessageCreatedEvent;
use context_management_contracts::session::session::events::MessageCreatedPayload;
use context_management_contracts::session::{Message, MessageExt};
use context_management_contracts::{EventEnvelope, SessionEventEnvelope};
use cordis_plugin_sdk::PluginRunContext;
use core_runtime_services::public_events::{
    ErasedMapping, EventDelivery, EventMapping, EventVisibility, Notification, NotificationScope,
    PublicEventMappingService,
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
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};

/// 在插件激活时登记运行时事件的公开投影；传输适配器缺席时由调用方跳过。
pub(crate) fn register(
    context: &PluginRunContext,
    registry: &PublicEventMappingService,
) -> std::io::Result<()> {
    registry.register(context, mappings())
}

/// 本代次观察到的每个会话最近一条用户或工具结果消息，作为助手回复的父消息。
#[derive(Default)]
struct ReplyParents(Mutex<HashMap<String, String>>);

impl ReplyParents {
    fn note(&self, session_id: &str, message_id: &str) {
        self.0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(session_id.to_owned(), message_id.to_owned());
    }

    fn parent_for_assistant(&self, session_id: &str) -> Option<String> {
        self.0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(session_id)
            .cloned()
    }
}

/// 运行时公开投影的映射；导出给测试与宿主在适配器上登记。
pub fn mappings() -> Vec<ErasedMapping> {
    let parents = Arc::new(ReplyParents::default());
    let reply_parent = {
        let parents = Arc::clone(&parents);
        EventMapping::<MessageCreatedEvent>::new(
            "agent_reply_parent",
            &[],
            EventVisibility::Workspace,
            move |envelope: &EventEnvelope<MessageCreatedPayload>| {
                let payload = &envelope.properties;
                // 工具结果是模型下一轮回复的输入：与用户消息一样作为助手回复的父消息。
                if matches!(payload.message, Message::User(_) | Message::Tool(_)) {
                    parents.note(envelope.session_id().as_str(), &payload.message.head().id.0);
                }
                None
            },
        )
        .into()
    };
    // 模型回复开始：`message.created` 先认定这一轮的助手消息；正文随后由内容块事件和会话
    // 写入产生的 `message.updated` 带出。自动重试的每次尝试有自己的消息标识，各发一条。
    let reply_started = {
        let parents = Arc::clone(&parents);
        EventMapping::<ev::LlmReplyStartedEvent>::new(
            "llm_reply_started",
            &["message.created"],
            EventVisibility::Workspace,
            move |payload| {
                let payload = &payload.properties;
                let session_id = payload.session_id.to_string();
                let parent_id = parents.parent_for_assistant(session_id.as_str());
                let mut notification = Notification {
                    event_type: "message.created",
                    scope: NotificationScope::Session {
                        session_id: session_id.as_str().to_owned(),
                    },
                    parent_session_id: None,
                    payload: serde_json::json!({ "sessionID": session_id.as_str() }),
                };
                notification.payload["info"] = reply_started_info(&payload, parent_id.as_deref());
                Some(notification)
            },
        )
        .into()
    };
    // 回复被放弃或失败：这条尝试对外认定过，按它认定时的消息标识发 `message.updated`，
    // `finish` 为失败并带原因，客户端据此结束这条助手消息。成功结束时没有这条通知。
    let reply_completed = {
        let parents = Arc::clone(&parents);
        EventMapping::<ev::LlmReplyCompletedEvent>::new(
            "llm_reply_completed",
            &["message.updated"],
            EventVisibility::Workspace,
            move |payload| {
                let payload = &payload.properties;
                let session_id = payload.session_id.to_string();
                let parent_id = parents.parent_for_assistant(session_id.as_str());
                let info = reply_failed_info(&payload, parent_id.as_deref())?;
                let mut notification = Notification {
                    event_type: "message.updated",
                    scope: NotificationScope::Session {
                        session_id: session_id.as_str().to_owned(),
                    },
                    parent_session_id: None,
                    payload: serde_json::json!({ "sessionID": session_id.as_str() }),
                };
                notification.payload["info"] = info;
                Some(notification)
            },
        )
        .into()
    };
    let state_changed = EventMapping::<ev::AgentStatusChangedEvent>::new(
        "agent_status_changed",
        &["session.state_changed"],
        EventVisibility::Workspace,
        move |payload| {
            let payload = &payload.properties;
            Some(Notification {
                event_type: "session.state_changed",
                scope: NotificationScope::Session {
                    session_id: payload.identity.session_id.as_str().to_owned(),
                },
                parent_session_id: None,
                payload: serde_json::to_value(session_state_changed(&payload)).ok()?,
            })
        },
    )
    .into();
    // 状态变为空闲时追加 `session.idle`；它不节流，所以单独注册一条映射。
    let idle = EventMapping::<ev::AgentStatusChangedEvent>::new(
        "agent_status_idle",
        &["session.idle"],
        EventVisibility::Workspace,
        move |payload| {
            let payload = &payload.properties;
            let properties = session_idle(&payload)?;
            let session_id = properties.session_id.clone();
            Some(Notification {
                event_type: "session.idle",
                scope: NotificationScope::Session {
                    session_id: session_id.as_str().to_owned(),
                },
                parent_session_id: None,
                payload: serde_json::to_value(properties).ok()?,
            })
        },
    )
    .into();
    let completed = EventMapping::<ev::AgentCompletedEvent>::new(
        "agent_completed",
        &["session.completed"],
        EventVisibility::Workspace,
        move |payload| {
            let payload = &payload.properties;
            let session_id = payload.identity.session_id.to_string();
            Some(Notification {
                event_type: "session.completed",
                scope: NotificationScope::Session {
                    session_id: session_id.as_str().to_owned(),
                },
                parent_session_id: None,
                payload: serde_json::to_value(session_completed(&payload)).ok()?,
            })
        },
    )
    .into();
    // 显式中止和运行错误共用 `session.error`，由这条映射生成对应载荷。
    let failed = EventMapping::<ev::AgentCompletedEvent>::new(
        "agent_completed_error",
        &["session.error"],
        EventVisibility::Workspace,
        move |payload| {
            let payload = &payload.properties;
            let properties = session_error(payload)?;
            let session_id = properties.session_id.clone()?;
            Some(Notification {
                event_type: "session.error",
                scope: NotificationScope::Session { session_id },
                parent_session_id: None,
                payload: serde_json::to_value(properties).ok()?,
            })
        },
    )
    .into();
    // 排队区：入队后的全量快照与一次出队取走的条目，都是 `core-wire` 定义好的
    // `session.queued_command_*` 通知。运行时只发布领域事实，这里按会话路由。
    let queue_snapshot = EventMapping::<crate::QueueSnapshotEvent>::new(
        "queue_snapshot",
        &["session.queued_command_snapshot"],
        EventVisibility::Workspace,
        move |payload| {
            let properties = &payload.properties;
            Some(Notification {
                event_type: "session.queued_command_snapshot",
                scope: NotificationScope::Session {
                    session_id: properties.session_id.as_str().to_owned(),
                },
                parent_session_id: None,
                payload: serde_json::to_value(queued_command_snapshot(properties)).ok()?,
            })
        },
    )
    .into();
    let queue_consumed = EventMapping::<crate::QueueConsumedEvent>::new(
        "queue_consumed",
        &["session.queued_command_consumed"],
        EventVisibility::Workspace,
        move |payload| {
            let properties = &payload.properties;
            Some(Notification {
                event_type: "session.queued_command_consumed",
                scope: NotificationScope::Session {
                    session_id: properties.session_id.as_str().to_owned(),
                },
                parent_session_id: None,
                payload: serde_json::to_value(queued_command_consumed(properties)).ok()?,
            })
        },
    )
    .into();
    let mut mappings = vec![
        reply_parent,
        reply_started,
        reply_completed,
        state_changed,
        idle,
        completed,
        failed,
        queue_snapshot,
        queue_consumed,
    ];
    // 8 条信封事件走注册器形态（双轨期与总线自挂监听并存，同编号自动去重）。
    mappings.push(
        EventMapping::<ev::LlmChunkReceivedEvent>::envelope_typed(EventDelivery::Instance).into(),
    );
    mappings.push(
        EventMapping::<ev::LlmBlockReceivedEvent>::envelope_typed(EventDelivery::Instance).into(),
    );
    mappings.push(
        EventMapping::<ev::ToolCallCompletedEvent>::envelope_typed(EventDelivery::Instance).into(),
    );
    mappings.push(
        EventMapping::<ev::ToolCallProgressEvent>::envelope_typed(EventDelivery::Instance).into(),
    );
    mappings.push(
        EventMapping::<ev::ToolCallFileEditedEvent>::envelope_typed(EventDelivery::Instance).into(),
    );
    mappings.push(
        EventMapping::<ev::ToolCallFileWatcherUpdatedEvent>::envelope_typed(EventDelivery::Instance)
            .into(),
    );
    mappings.push(
        EventMapping::<ev::LiveTokenEvent>::envelope_typed(EventDelivery::Instance).into(),
    );
    mappings.push(
        EventMapping::<ev::LiveToolPhaseEvent>::envelope_typed(EventDelivery::Instance).into(),
    );
    mappings
}

/// 对外状态：忙碌对应 wire 里的 `running`。
fn session_state_changed(payload: &ev::AgentStatusChanged) -> EventSessionStateChangedProperties {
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
fn session_idle(payload: &ev::AgentStatusChanged) -> Option<EventSessionIdleProperties> {
    (payload.status == VisibilityStatus::Idle).then(|| EventSessionIdleProperties {
        session_id: payload.identity.session_id.to_string(),
        running_subagents: None,
    })
}

/// 请求过中止或被中断按中止报告；否则失败按失败，其余按完成。
fn session_completed(payload: &ev::AgentCompleted) -> EventSessionCompletedProperties {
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

/// 运行没有成功结束才发 `session.error`：显式中止按用户取消报告，其余情况取最后一个 Loop
/// 错误或实例级故障。
///
/// 成功结束的运行不发。运行记录保留途中出过的错误，例如已被响应式压缩恢复的上下文
/// 超限；这类错误在恢复成功时即被丢弃，再作为终态错误发出会让客户端把成功的运行
/// 显示成失败。
fn session_error(payload: &ev::AgentCompleted) -> Option<EventSessionErrorProperties> {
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

/// `session.queued_command_snapshot`：排队区全量快照，按受理顺序排列。
///
/// 运行时只有一种输入类型，`inputType` 固定为 `prompt`；时间单位是 Unix 毫秒。
fn queued_command_snapshot(payload: &crate::QueueSnapshot) -> EventQueuedCommandSnapshotProperties {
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
fn queued_command_consumed(payload: &crate::QueueConsumed) -> EventQueuedCommandConsumedProperties {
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
fn reply_started_info(payload: &ev::LlmReplyStarted, parent_id: Option<&str>) -> serde_json::Value {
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
fn reply_failed_info(
    payload: &ev::LlmReplyCompleted,
    parent_id: Option<&str>,
) -> Option<serde_json::Value> {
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

/// 当前时间，Unix 纪元起的毫秒数。
fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|passed| u64::try_from(passed.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}

#[cfg(test)]
#[path = "../../tests/unit/plugin/public_events/tests.rs"]
mod tests;
