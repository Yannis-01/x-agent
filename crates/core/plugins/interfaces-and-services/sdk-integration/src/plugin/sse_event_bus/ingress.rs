//! 公开领域事件的接收侧入口。
//!
//! 业务插件只发布带统一外层的领域事件，不接触总线。分片、内容块和工具调用
//! 结束由这里监听并接纳：校验外层可见性、按会话目录解析归属、把领域载荷投影
//! 成总线事件后请求落盘。落盘结果不回传发布方（fire-and-forget），失败只记
//! 日志；重开后的去重由发布键（事件标识）兜底。

use agent_runtime_contracts::services::execution_and_scheduling::events as ev;
use agent_runtime_contracts::services::execution_and_scheduling::events::EventEnvelope;
use core_contracts::sse_event::EventAppendInput;
use core_runtime_services::event_scopes::EventScopesService;
use std::sync::Arc;

use super::service::SseEventBusService;
use crate::plugin::sdk_event_adapter::{part_delta, part_updated, tool_call_part_updated};

const LOG_TARGET: &str = "sdk_integration::sse_event_bus::ingress";

/// 成功写入且经过可见性与归属校验的运行进度。仅在同步回调期间借用领域事件。
#[derive(Clone, Copy)]
pub enum AcceptedProgress<'a> {
    Chunk(&'a ev::LlmChunkReceived),
    Block(&'a ev::LlmBlockReceived),
    ToolCompleted(&'a ev::ToolCallCompleted),
}

impl<'a> AcceptedProgress<'a> {
    fn session_id(self) -> &'a str {
        match self {
            Self::Chunk(chunk) => chunk.session_id.as_str(),
            Self::Block(block) => block.session_id.as_str(),
            Self::ToolCompleted(tool) => tool.session_id.as_str(),
        }
    }
}

/// 接收一个公开的模型分片：投影后落盘。
pub(super) fn chunk(
    scopes: &Arc<EventScopesService>,
    service: &SseEventBusService,
    event: &EventEnvelope<ev::LlmChunkReceived>,
) {
    let Ok(properties) = serde_json::to_value(part_delta(&event.properties)) else {
        reject("chunk_payload_not_serializable");
        return;
    };
    append(
        scopes,
        service,
        event,
        "message.part.delta",
        properties,
        AcceptedProgress::Chunk(&event.properties),
    );
}

/// 接收一个公开的内容块状态：不可渲染的内容不发。
pub(super) fn block(
    scopes: &Arc<EventScopesService>,
    service: &SseEventBusService,
    event: &EventEnvelope<ev::LlmBlockReceived>,
) {
    let Some(properties) = part_updated(&event.properties) else {
        return;
    };
    let Ok(properties) = serde_json::to_value(properties) else {
        reject("block_payload_not_serializable");
        return;
    };
    append(
        scopes,
        service,
        event,
        "message.part.updated",
        properties,
        AcceptedProgress::Block(&event.properties),
    );
}

/// 接收一个公开的工具调用结束状态：被跳过和结果未知时不发。
pub(super) fn tool_completed(
    scopes: &Arc<EventScopesService>,
    service: &SseEventBusService,
    event: &EventEnvelope<ev::ToolCallCompleted>,
) {
    let Some(properties) = tool_call_part_updated(&event.properties) else {
        return;
    };
    let Ok(properties) = serde_json::to_value(properties) else {
        reject("tool_payload_not_serializable");
        return;
    };
    append(
        scopes,
        service,
        event,
        "message.part.updated",
        properties,
        AcceptedProgress::ToolCompleted(&event.properties),
    );
}

/// 共用落盘路径：可见性门禁、会话目录解析归属、追加并接受失败报警。
fn append<P>(
    scopes: &Arc<EventScopesService>,
    service: &SseEventBusService,
    event: &EventEnvelope<P>,
    event_type: &str,
    properties: serde_json::Value,
    progress: AcceptedProgress<'_>,
) {
    if event.visibility != ev::EventVisibility::Public {
        return;
    }
    let Some(session_id) = event.session_id.clone() else {
        reject("event_without_session");
        return;
    };
    if session_id != progress.session_id() {
        reject("event_session_mismatch");
        return;
    }
    // 归属只信宿主签发的会话目录：会话未绑定或已释放的事件直接丢弃。
    let Some(workspace) = scopes
        .0
        .session(&session_id)
        .and_then(|binding| binding.origin().workspace.clone())
    else {
        reject("event_session_unbound");
        return;
    };
    let input = EventAppendInput::new(event_type, Some(session_id), properties);
    if service
        .accept(
            Some(workspace),
            event.uuid.clone(),
            issued_at(),
            input,
            Some(progress),
        )
        .is_err()
    {
        tracing::warn!(target: LOG_TARGET, "public_event_append_rejected");
    }
}

fn reject(reason: &'static str) {
    tracing::warn!(target: LOG_TARGET, reason, "public_event_rejected");
}

/// 当前时间，Unix 纪元起的纳秒数；系统时间早于纪元时为 0。
fn issued_at() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_nanos().min(i64::MAX as u128) as i64)
        .unwrap_or_default()
}

#[cfg(test)]
#[path = "../../../tests/unit/plugin/sse_event_bus/ingress.rs"]
mod tests;
