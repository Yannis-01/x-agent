//! 将公开事件和控制帧转换为 SDK 的 SSE 输出格式。
mod data;
mod permission;
mod server;

use sdk_integration_contracts::services::sse_output::{
    SseOutputError, SseOutputFrame, SseWireFrame,
};
use serde_json::{Map, Value};
use std::{collections::HashMap, sync::LazyLock};

struct AdaptedEvent {
    sdk_type: &'static str,
    properties: Value,
}

type EventAdapter = fn(&Map<String, Value>) -> Result<AdaptedEvent, SseOutputError>;

static EVENT_ADAPTERS: LazyLock<HashMap<&str, EventAdapter>> =
    LazyLock::new(|| HashMap::from([("permission.timeout", permission::timeout as EventAdapter)]));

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
