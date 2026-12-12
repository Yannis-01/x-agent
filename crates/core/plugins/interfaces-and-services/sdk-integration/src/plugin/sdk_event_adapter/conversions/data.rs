//! 业务事件共用的 SDK 数据帧格式。
use core_contracts::sse_event::{EnvelopeVisibility, PublicEventEnvelope};
use sdk_integration_contracts::services::sse_output::{SseOutputError, SseWireFrame};
use serde_json::json;

pub(super) fn convert(
    event: &PublicEventEnvelope,
    fact_id: &str,
    parent_session_id: Option<&str>,
    global: bool,
    adapter: Option<super::EventAdapter>,
) -> Result<SseWireFrame, SseOutputError> {
    if event.visibility != EnvelopeVisibility::Public {
        return Err(SseOutputError::InvalidEnvelope);
    }
    let passthrough = || {
        let mut properties = event
            .properties
            .as_object()
            .cloned()
            .ok_or(SseOutputError::InvalidEnvelope)?;
        if let Some(session_id) = &event.session_id {
            properties.insert("sessionID".into(), json!(session_id));
        }
        if let Some(parent) = parent_session_id {
            properties.insert("parentSessionID".into(), json!(parent));
        }
        Ok::<_, SseOutputError>((event.r#type.as_str(), serde_json::Value::Object(properties)))
    };
    let (event_type, properties) = match adapter {
        Some(adapt) => match adapt(event)? {
            Some(adapted) => (adapted.sdk_type, adapted.properties),
            // 转换函数不处理的记录（例如升级前写入的 SDK 格式载荷）保持原样。
            None => passthrough()?,
        },
        None => passthrough()?,
    };

    let payload = json!({"id": fact_id, "type": event_type, "properties": properties});
    let data = if global {
        json!({"directory": event.workspace, "payload": payload})
    } else {
        payload
    };
    Ok(SseWireFrame {
        event: event_type.to_owned(),
        data,
    })
}

#[cfg(test)]
#[path = "../../../../tests/unit/plugin/sdk_event_adapter/conversions/data.rs"]
mod tests;
