//! SSE 帧编码：实例级扁平 / 全局级嵌套 / 传输层信号。
//!
//! 统一瞬态帧型：不写 `id` 行——浏览器因此不产生 Last-Event-ID 期待，
//! 与"无回放、恢复走快照"的模型一致。事件类型行与数据行保留，
//! 数据体内的 `id` 仅作诊断。

use super::transform::event_properties;
use axum::response::sse::Event as SseEvent;
use core_contracts::sse_event::ServerEvent;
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

/// `server.connected`：携带服务纪元（总线实例身份），客户端比对触发快照对齐。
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

/// `server.stream_reset`：本连接跳过了一段实时事件（广播或定向通道消费落后），
/// 客户端应拉取权威快照对齐状态。
pub(crate) fn stream_reset(reason: &str, current_event_id: &str) -> EncodeResult {
    SseEvent::default()
        .event("server.stream_reset")
        .json_data(json!({
            "reason": reason,
            "current_event_id": current_event_id,
        }))
}

/// 实例级/流式增量事件（扁平格式 `{ id, type, properties }`）。
pub(crate) fn data_event(event: &ServerEvent) -> EncodeResult {
    validate_event_type(&event.event_type)?
        .event(&event.event_type)
        .json_data(json!({
            "id": event.id,
            "type": event.event_type,
            "properties": event_properties(event),
        }))
}

/// 全局级事件（嵌套格式 `{ directory, payload: { id, type, properties } }`）。
pub(crate) fn global_event(event: &ServerEvent) -> EncodeResult {
    validate_event_type(&event.event_type)?
        .event(&event.event_type)
        .json_data(json!({
            "directory": event.directory(),
            "payload": {
                "id": event.id,
                "type": event.event_type,
                "properties": event_properties(event),
            },
        }))
}
