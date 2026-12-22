//! MCP 问询与工具目录事件的 SDK 帧翻译。

use super::{AdaptedEvent, EventAdapter};
use core_contracts::sse_event::PublicEventEnvelope;
use core_wire::events::mcp::{
    EventMcpElicitationCompleteProperties, EventMcpElicitationRequestProperties,
    EventMcpToolsChangedProperties,
};
use sdk_integration_contracts::services::sse_output::SseOutputError;
use serde::Deserialize;
use serde_json::Value;

pub(super) const ADAPTERS: &[(&str, EventAdapter)] = &[
    ("mcp/elicitation.requested", elicitation_request),
    ("mcp/elicitation.completed", elicitation_completed),
    ("mcp/tools.changed", tools_changed),
];

fn required(event: &PublicEventEnvelope, key: &str) -> Result<String, SseOutputError> {
    event
        .properties
        .get(key)
        .and_then(Value::as_str)
        .map(str::to_owned)
        .ok_or(SseOutputError::InvalidEnvelope)
}

fn elicitation_request(
    event: &PublicEventEnvelope,
) -> Result<Option<AdaptedEvent>, SseOutputError> {
    let source = &event.properties;
    AdaptedEvent::new(EventMcpElicitationRequestProperties {
        server_name: required(event, "server_name")?,
        mode: Deserialize::deserialize(source.get("mode").ok_or(SseOutputError::InvalidEnvelope)?)
            .map_err(|_| SseOutputError::ConversionFailed)?,
        message: required(event, "message")?,
        elicitation_id: Some(required(event, "elicitation_id")?),
        request_id: None,
        requested_schema: source
            .get("requested_schema")
            .filter(|value| !value.is_null())
            .cloned(),
        url: Option::<String>::deserialize(&source["url"])
            .map_err(|_| SseOutputError::ConversionFailed)?,
        session_id: event.session_id.clone(),
    })
    .map(Some)
}

fn elicitation_completed(
    event: &PublicEventEnvelope,
) -> Result<Option<AdaptedEvent>, SseOutputError> {
    AdaptedEvent::new(EventMcpElicitationCompleteProperties {
        server_name: required(event, "server_name")?,
        elicitation_id: required(event, "elicitation_id")?,
        session_id: event.session_id.clone(),
    })
    .map(Some)
}

fn tools_changed(event: &PublicEventEnvelope) -> Result<Option<AdaptedEvent>, SseOutputError> {
    AdaptedEvent::new(EventMcpToolsChangedProperties {
        server: required(event, "server_name")?,
        session_id: event.session_id.clone(),
    })
    .map(Some)
}

#[cfg(test)]
#[path = "../../../../tests/unit/plugin/sdk_event_adapter/conversions/mcp.rs"]
mod tests;
