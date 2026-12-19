//! MCP 问询与工具目录事件的 SDK 帧翻译。
//!
//! 账本保存领域事件名（如 `mcp/elicitation.requested`）与业务载荷（snake_case），
//! SDK 属性类型未声明 `sessionID`，因此保留原有 JSON 映射，按需带上信封中的会话标识。

use super::{AdaptedEvent, EventAdapter};
use core_contracts::sse_event::PublicEventEnvelope;
use sdk_integration_contracts::services::sse_output::SseOutputError;
use serde_json::{Value, json};

pub(super) const ADAPTERS: &[(&str, EventAdapter)] = &[
    ("mcp/elicitation.requested", elicitation_request),
    ("mcp/elicitation.completed", elicitation_completed),
    ("mcp/tools.changed", tools_changed),
];

/// SDK 的 `mcp.elicitation_request`：字段改驼峰，可选字段缺省不输出。
fn elicitation_request(
    event: &PublicEventEnvelope,
) -> Result<Option<AdaptedEvent>, SseOutputError> {
    let Some(source) = event.properties.as_object() else {
        return Err(SseOutputError::InvalidEnvelope);
    };
    let field = |key: &str| {
        source
            .get(key)
            .cloned()
            .ok_or(SseOutputError::InvalidEnvelope)
    };
    let mut payload = json!({
        "serverName": field("server_name")?,
        "mode": field("mode")?,
        "message": field("message")?,
        "elicitationId": field("elicitation_id")?,
    });
    if let Some(schema) = source
        .get("requested_schema")
        .filter(|value| !value.is_null())
    {
        payload["requestedSchema"] = schema.clone();
    }
    if let Some(url) = source.get("url").filter(|value| !value.is_null()) {
        payload["url"] = url.clone();
    }
    Ok(Some(AdaptedEvent::from_parts(
        "mcp.elicitation_request",
        inject_session(payload, event),
    )))
}

/// SDK 的 `mcp.elicitation_complete`：结果与内容不外发。
fn elicitation_completed(
    event: &PublicEventEnvelope,
) -> Result<Option<AdaptedEvent>, SseOutputError> {
    let Some(source) = event.properties.as_object() else {
        return Err(SseOutputError::InvalidEnvelope);
    };
    let field = |key: &str| {
        source
            .get(key)
            .cloned()
            .ok_or(SseOutputError::InvalidEnvelope)
    };
    let payload = json!({
        "serverName": field("server_name")?,
        "elicitationId": field("elicitation_id")?,
    });
    Ok(Some(AdaptedEvent::from_parts(
        "mcp.elicitation_complete",
        inject_session(payload, event),
    )))
}

/// SDK 的 `mcp.tools.changed`：工具数量不外发。
fn tools_changed(event: &PublicEventEnvelope) -> Result<Option<AdaptedEvent>, SseOutputError> {
    let Some(source) = event.properties.as_object() else {
        return Err(SseOutputError::InvalidEnvelope);
    };
    let server = source
        .get("server_name")
        .cloned()
        .ok_or(SseOutputError::InvalidEnvelope)?;
    Ok(Some(AdaptedEvent::from_parts(
        "mcp.tools.changed",
        inject_session(json!({"server": server}), event),
    )))
}

/// 与旧直通口径一致：信封外层带会话时把 `sessionID` 注入对外载荷。
fn inject_session(mut payload: Value, event: &PublicEventEnvelope) -> Value {
    if let Some(session_id) = &event.session_id {
        payload["sessionID"] = json!(session_id);
    }
    payload
}

#[cfg(test)]
#[path = "../../../../tests/unit/plugin/sdk_event_adapter/conversions/mcp.rs"]
mod tests;
