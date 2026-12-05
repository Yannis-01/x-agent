use core_contracts::sse_event::ServerEvent;
use core_wire::events::server::{
    EventServerHeartbeat, EventServerHeartbeatProperties, EventServerHeartbeatType,
};
use serde::Deserialize;

// 该为示例，比如如果加session.created的话，应该新增一个session.rs，在该领域文件里去做转换
pub(super) fn heartbeat(event: &ServerEvent) -> serde_json::Result<EventServerHeartbeat> {
    let input = &event.payload;
    let interval_ms = f64::deserialize(input.get("intervalMs").unwrap_or(&input["interval_ms"]))?;
    Ok(EventServerHeartbeat {
        id: event.id.clone(),
        field_type: EventServerHeartbeatType::ServerHeartbeat,
        properties: EventServerHeartbeatProperties { interval_ms },
    })
}
