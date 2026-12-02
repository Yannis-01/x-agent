//! 事件转换链：传输层事件跳过、类型别名与属性体构造。

use core_contracts::sse_event::ServerEvent;
use serde_json::{Map, Value, json};

/// 传输层事件：由 SSE 流现场生成，总线不承载，也不回放。
pub(crate) const TRANSPORT_EVENT_TYPES: [&str; 3] = [
    "server.connected",
    "server.heartbeat",
    "server.replay_truncated",
];

/// 回放阶段必须跳过的事件：实例销毁重放会造成重连死循环。
pub(crate) const REPLAY_SKIP_EVENT_TYPES: [&str; 1] = ["server.instance.disposed"];

/// 判断事件是否为传输层事件（总线流内跳过，由流自身生成）。
pub(crate) fn is_transport_event(event_type: &str) -> bool {
    TRANSPORT_EVENT_TYPES.contains(&event_type)
}

/// 判断事件是否应跳过回放。
pub(crate) fn is_replay_skipped(event_type: &str) -> bool {
    REPLAY_SKIP_EVENT_TYPES.contains(&event_type)
}

/// 构造扁平化属性体：payload 展开 + `sessionID` 供客户端软分流。
///
/// payload 非对象时包裹为 `{ "value": ... }`，保证属性体始终是对象。
pub(crate) fn event_properties(event: &ServerEvent) -> Value {
    let mut properties = match event.payload.clone() {
        Value::Object(map) => map,
        other => {
            let mut map = Map::new();
            map.insert("value".into(), other);
            map
        }
    };
    if let Some(session_id) = &event.session_id {
        properties.insert("sessionID".into(), json!(session_id));
    }
    if let Some(parent) = &event.parent_session_id {
        properties.insert("parentSessionID".into(), json!(parent));
    }
    Value::Object(properties)
}
