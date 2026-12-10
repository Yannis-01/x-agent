use core_contracts::sse_event::EnvelopeVisibility;
use sdk_integration_contracts::services::sse_output::{
    SseOutputAdapter, SseOutputError, SseOutputFrame, SseWireFrame,
};
use serde_json::json;

pub(crate) struct LegacyOutput {
    pub generation: cordis_plugin_sdk::GenerationCancellation,
}

impl SseOutputAdapter for LegacyOutput {
    fn convert(&self, frame: &SseOutputFrame) -> Result<SseWireFrame, SseOutputError> {
        if self.generation.is_cancelled() {
            return Err(SseOutputError::Unavailable);
        }
        let (event_type, data) = match frame {
            SseOutputFrame::Data {
                event,
                fact_id,
                parent_session_id,
                global,
            } => {
                if event.visibility != EnvelopeVisibility::Public {
                    return Err(SseOutputError::InvalidEnvelope);
                }
                let mut properties = event
                    .properties
                    .as_object()
                    .cloned()
                    .ok_or(SseOutputError::InvalidEnvelope)?;
                if event.r#type == "permission.timeout" && !properties.contains_key("requestId") {
                    if let Some(request_id) = properties.get("requestID").cloned() {
                        properties.insert("requestId".into(), request_id);
                    }
                }
                if let Some(session_id) = &event.session_id {
                    properties.insert("sessionID".into(), json!(session_id));
                }
                if let Some(parent) = parent_session_id {
                    properties.insert("parentSessionID".into(), json!(parent));
                }
                let payload =
                    json!({"id": fact_id, "type": event.r#type, "properties": properties});
                let data = if *global {
                    json!({"directory": event.workspace, "payload": payload})
                } else {
                    payload
                };
                (event.r#type.clone(), data)
            }
            SseOutputFrame::Connected { epoch, .. } => {
                ("server.connected".into(), json!({"epoch": epoch}))
            }
            SseOutputFrame::Heartbeat { interval_ms } => (
                "server.heartbeat".into(),
                json!({"interval_ms": interval_ms}),
            ),
            SseOutputFrame::Checkpoint { .. } => return Err(SseOutputError::ConversionFailed),
            SseOutputFrame::Reset {
                reason,
                current_event_id,
                ..
            } => (
                "server.stream_reset".into(),
                json!({"reason": reason, "current_event_id": current_event_id}),
            ),
        };
        Ok(SseWireFrame {
            event: event_type,
            data,
        })
    }
}
