use core_wire::events::server::{
    EventServerConnected, EventServerConnectedType, EventServerHeartbeat,
    EventServerHeartbeatProperties, EventServerHeartbeatType,
};
use sdk_integration_contracts::services::sse_output::SseWireFrame;
use serde_json::json;
use std::collections::BTreeMap;

pub(super) fn connected(epoch: &str, id: Option<&str>) -> SseWireFrame {
    let data = json!(EventServerConnected {
        id: id.unwrap_or_default().to_owned(),
        field_type: EventServerConnectedType::ServerConnected,
        properties: BTreeMap::from([("epoch".to_owned(), json!(epoch))]),
    });
    SseWireFrame {
        event: "server.connected".into(),
        data,
    }
}

pub(super) fn heartbeat(interval_ms: u64, id: Option<&str>) -> SseWireFrame {
    let data = json!(EventServerHeartbeat {
        id: id.unwrap_or_default().to_owned(),
        field_type: EventServerHeartbeatType::ServerHeartbeat,
        properties: EventServerHeartbeatProperties {
            interval_ms: interval_ms as f64,
        },
    });
    SseWireFrame {
        event: "server.heartbeat".into(),
        data,
    }
}

pub(super) fn stream_reset(reason: &str, current_event_id: &str) -> SseWireFrame {
    SseWireFrame {
        event: "server.stream_reset".into(),
        data: json!({"reason": reason, "current_event_id": current_event_id}),
    }
}

#[cfg(test)]
#[path = "../../../../tests/unit/plugin/sdk_event_adapter/conversions/server.rs"]
mod tests;
