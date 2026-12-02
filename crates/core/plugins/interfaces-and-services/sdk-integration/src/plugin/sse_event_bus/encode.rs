//! SSE 帧编码：实例级扁平 / 全局级嵌套 / 传输层事件。
//!
//! 传输层事件（connected / heartbeat / replay_truncated）不带 `id` 行，
//! 浏览器保留上一个持久 Last-Event-ID；流式增量同样不带 `id` 行，
//! 不推进持久游标。

use super::transform::event_properties;
use axum::response::sse::Event as SseEvent;
use core_contracts::sse_event::{ReplayTruncated, ServerEvent};
use serde_json::json;

pub(crate) type EncodeResult = Result<SseEvent, axum::Error>;

/// axum 的 `Event::event` 遇到换行/回车/空字符会 panic（不是返回错误）。
/// 事件类型来自发布方，先校验再编码，让连接按"单条转换失败"降级而不是崩溃。
pub(crate) fn validate_event_type(event_type: &str) -> EncodeResult {
    if event_type.contains(['\n', '\r', '\0']) {
        return Err(axum::Error::new(
            "event type contains invalid SSE characters",
        ));
    }
    Ok(SseEvent::default())
}

/// `server.connected`：携带服务纪元，客户端比对判断服务是否换实例。
pub(crate) fn connected(epoch: &str) -> EncodeResult {
    SseEvent::default()
        .event("server.connected")
        .json_data(json!({ "epoch": epoch }))
}

/// `server.heartbeat`：心跳周期事件。
pub(crate) fn heartbeat(interval_ms: u64) -> EncodeResult {
    SseEvent::default()
        .event("server.heartbeat")
        .json_data(json!({ "interval_ms": interval_ms }))
}

/// `server.replay_truncated`：截断信号，客户端丢弃游标走 REST 刷新。
pub(crate) fn replay_truncated(truncation: &ReplayTruncated) -> EncodeResult {
    SseEvent::default()
        .event("server.replay_truncated")
        .json_data(json!({
            "reason": truncation.reason.as_str(),
            "last_event_id": truncation.last_event_id,
            "current_event_id": truncation.current_event_id,
        }))
}

/// 实例级事件（扁平格式 `{ id, type, properties }`），带 `id` 行推进游标。
pub(crate) fn instance_event(event: &ServerEvent) -> EncodeResult {
    validate_event_type(&event.event_type)?
        .id(&event.id)
        .event(&event.event_type)
        .json_data(json!({
            "id": event.id,
            "sourceID": event.source_id,
            "sourceSequence": event.source_sequence.map(|sequence| sequence.to_string()),
            "type": event.event_type,
            "properties": event_properties(event),
        }))
}

/// 全局级事件（嵌套格式 `{ directory, payload: { id, type, properties } }`）。
pub(crate) fn global_event(event: &ServerEvent) -> EncodeResult {
    validate_event_type(&event.event_type)?
        .id(&event.id)
        .event(&event.event_type)
        .json_data(json!({
            "directory": event.directory(),
            "payload": {
                "id": event.id,
                "sourceID": event.source_id,
                "sourceSequence": event.source_sequence.map(|sequence| sequence.to_string()),
                "type": event.event_type,
                "properties": event_properties(event),
            },
        }))
}

/// 流式增量：不带 `id` 行（瞬态，不推进持久游标），按会话软分流。
pub(crate) fn streaming_event(event: &ServerEvent) -> EncodeResult {
    validate_event_type(&event.event_type)?
        .event(&event.event_type)
        .json_data(json!({
            "id": event.id,
            "type": event.event_type,
            "properties": event_properties(event),
        }))
}
