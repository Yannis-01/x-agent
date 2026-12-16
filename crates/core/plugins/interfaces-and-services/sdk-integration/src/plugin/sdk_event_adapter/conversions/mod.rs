//! 将公开事件和控制帧转换为 SDK 的 SSE 输出格式。
mod data;
mod message;
mod permission;
mod runtime;
mod server;

use core_contracts::sse_event::PublicEventEnvelope;
use sdk_integration_contracts::services::sse_output::{
    SseOutputError, SseOutputFrame, SseWireFrame,
};
use serde_json::Value;
use std::{collections::HashMap, sync::LazyLock};

struct AdaptedEvent {
    sdk_type: &'static str,
    properties: Value,
}

/// 按事件类型登记的转换函数：返回 `None` 表示这条记录保持原样输出。
type EventAdapter = fn(&PublicEventEnvelope) -> Result<Option<AdaptedEvent>, SseOutputError>;

static EVENT_ADAPTERS: LazyLock<HashMap<&str, EventAdapter>> = LazyLock::new(|| {
    HashMap::from([
        ("message.removed", message::removed as EventAdapter),
        ("permission.asked", permission::asked as EventAdapter),
        ("permission.replied", permission::replied as EventAdapter),
        ("permission.timeout", permission::timeout as EventAdapter),
        (
            "permission.mode_changed",
            permission::mode_changed as EventAdapter,
        ),
        (
            "permission.rules_updated",
            permission::rules_updated as EventAdapter,
        ),
        // 账本里的领域信封记录：读到这里才翻译成 SDK 帧；写入侧不做投影。
        (
            "agent-runtime/loop.llm_chunk_received",
            runtime::llm_chunk_received as EventAdapter,
        ),
        (
            "agent-runtime/loop.llm_block_received",
            runtime::llm_block_received as EventAdapter,
        ),
        (
            "agent-runtime/loop.tool_call_completed",
            runtime::tool_call_completed as EventAdapter,
        ),
        (
            "agent-runtime/loop.tool_call_progress",
            runtime::tool_call_progress as EventAdapter,
        ),
        (
            "agent-runtime/loop.tool_file_edited",
            runtime::tool_file_edited as EventAdapter,
        ),
        (
            "agent-runtime/loop.tool_file_watcher_updated",
            runtime::tool_file_watcher_updated as EventAdapter,
        ),
        (
            "agent-runtime/loop.live_token",
            runtime::live_token as EventAdapter,
        ),
        (
            "agent-runtime/loop.live_tool_phase",
            runtime::live_tool_phase as EventAdapter,
        ),
    ])
});
pub(super) fn convert(frame: &SseOutputFrame) -> Result<SseWireFrame, SseOutputError> {
    match frame {
        SseOutputFrame::Data {
            event,
            fact_id,
            parent_session_id,
            global,
        } => data::convert(
            event,
            fact_id,
            parent_session_id.as_deref(),
            *global,
            EVENT_ADAPTERS.get(event.r#type.as_str()).copied(),
        ),
        SseOutputFrame::Connected { epoch, .. } => Ok(server::connected(epoch)),
        SseOutputFrame::Heartbeat { interval_ms } => Ok(server::heartbeat(*interval_ms)),
        SseOutputFrame::Reset {
            reason,
            current_event_id,
            ..
        } => Ok(server::stream_reset(reason, current_event_id)),
        SseOutputFrame::Checkpoint { .. } => Err(SseOutputError::ConversionFailed),
    }
}
