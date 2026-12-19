//! MCP 问询与工具目录事件的 SDK 帧翻译。
//!
//! 账本保存领域事件名（如 `mcp/elicitation.requested`）与业务载荷（snake_case），
//! 读侧转换为 SDK 事件名与属性，外层会话标识只用于路由。

use super::{AdaptedEvent, EventAdapter};
use core_contracts::sse_event::PublicEventEnvelope;
use core_wire::events::mcp::{
    EventMcpElicitationCompleteProperties, EventMcpElicitationRequestProperties,
    EventMcpElicitationRequestPropertiesMode, EventMcpToolsChangedProperties,
};
use sdk_integration_contracts::services::sse_output::SseOutputError;
use serde_json::{Value, json};

pub(super) const ADAPTERS: &[(&str, EventAdapter)] = &[
    ("mcp/elicitation.requested", elicitation_request),
    ("mcp/elicitation.completed", elicitation_completed),
    ("mcp/tools.changed", tools_changed),
];

/// SDK 的 `mcp.elicitation_request`：字段改驼峰，剔除会话；可选字段缺省不输出。
fn elicitation_request(
    event: &PublicEventEnvelope,
) -> Result<Option<AdaptedEvent>, SseOutputError> {
    let server_name = text(event, "server_name")?;
    let message = text(event, "message")?;
    let elicitation_id = text(event, "elicitation_id")?;
    let mode = text(event, "mode")?;
    let schema = event
        .properties
        .get("requested_schema")
        .filter(|v| !v.is_null());
    let url = event.properties.get("url").filter(|v| !v.is_null());

    // 旧记录中的 text 模式和非对象 Schema 无法用 SDK 属性表达。
    if mode == "text" || schema.is_some_and(|v| !v.is_object()) {
        let mut payload = json!({
            "serverName": server_name,
            "mode": mode,
            "message": message,
            "elicitationId": elicitation_id,
        });
        if let Some(schema) = schema {
            payload["requestedSchema"] = schema.clone();
        }
        if let Some(url) = url {
            payload["url"] = url.clone();
        }
        return Ok(Some(AdaptedEvent::from_parts(
            "mcp.elicitation_request",
            payload,
        )));
    }

    AdaptedEvent::new(EventMcpElicitationRequestProperties {
        server_name,
        mode: match mode.as_str() {
            "form" => EventMcpElicitationRequestPropertiesMode::Form,
            "url" => EventMcpElicitationRequestPropertiesMode::Url,
            _ => return Err(SseOutputError::InvalidEnvelope),
        },
        message,
        elicitation_id: Some(elicitation_id),
        request_id: None,
        requested_schema: schema
            .map(serde::Deserialize::deserialize)
            .transpose()
            .map_err(|_| SseOutputError::InvalidEnvelope)?,
        url: url
            .map(serde::Deserialize::deserialize)
            .transpose()
            .map_err(|_| SseOutputError::InvalidEnvelope)?,
    })
    .map(Some)
}

/// SDK 的 `mcp.elicitation_complete`：只保留服务器与问询标识，结果与内容不外发。
fn elicitation_completed(
    event: &PublicEventEnvelope,
) -> Result<Option<AdaptedEvent>, SseOutputError> {
    AdaptedEvent::new(EventMcpElicitationCompleteProperties {
        server_name: text(event, "server_name")?,
        elicitation_id: text(event, "elicitation_id")?,
    })
    .map(Some)
}

/// SDK 的 `mcp.tools.changed`：对外只有 `server` 一个字段，工具数量不外发。
fn tools_changed(event: &PublicEventEnvelope) -> Result<Option<AdaptedEvent>, SseOutputError> {
    AdaptedEvent::new(EventMcpToolsChangedProperties {
        server: text(event, "server_name")?,
    })
    .map(Some)
}

fn text(event: &PublicEventEnvelope, key: &str) -> Result<String, SseOutputError> {
    event
        .properties
        .get(key)
        .and_then(Value::as_str)
        .map(str::to_owned)
        .ok_or(SseOutputError::InvalidEnvelope)
}

#[cfg(test)]
#[path = "../../../../tests/unit/plugin/sdk_event_adapter/conversions/mcp.rs"]
mod tests;
