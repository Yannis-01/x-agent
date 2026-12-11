use super::AdaptedEvent;
use core_wire::events::permission::EventPermissionTimeoutProperties;
use sdk_integration_contracts::services::sse_output::SseOutputError;
use serde_json::{Map, Value, json};

pub(super) fn timeout(source: &Map<String, Value>) -> Result<AdaptedEvent, SseOutputError> {
    let request_id = source
        .get("requestId")
        .or_else(|| source.get("requestID"))
        .and_then(Value::as_str)
        .ok_or(SseOutputError::InvalidEnvelope)?;
    let reason = source
        .get("reason")
        .and_then(Value::as_str)
        .ok_or(SseOutputError::InvalidEnvelope)?;
    Ok(AdaptedEvent {
        sdk_type: "permission.timeout",
        properties: json!(EventPermissionTimeoutProperties {
            request_id: request_id.to_owned(),
            reason: reason.to_owned(),
        }),
    })
}
