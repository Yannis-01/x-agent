use core_wire::events::server::EventServerHeartbeatProperties;
use sdk_integration_contracts::services::sse_output::SseWireFrame;
use serde_json::json;
use std::collections::BTreeMap;

pub(super) fn connected(epoch: &str) -> SseWireFrame {
    SseWireFrame {
        event: "server.connected".into(),
        data: json!(BTreeMap::from([("epoch".to_owned(), json!(epoch))])),
    }
}

pub(super) fn heartbeat(interval_ms: u64) -> SseWireFrame {
    SseWireFrame {
        event: "server.heartbeat".into(),
        data: json!(EventServerHeartbeatProperties {
            interval_ms: interval_ms as f64
        }),
    }
}

pub(super) fn stream_reset(reason: &str, current_event_id: &str) -> SseWireFrame {
    SseWireFrame {
        event: "server.stream_reset".into(),
        data: json!({"reason": reason, "current_event_id": current_event_id}),
    }
}
