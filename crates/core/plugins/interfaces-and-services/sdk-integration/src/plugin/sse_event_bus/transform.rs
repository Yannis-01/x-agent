//! 把已保存事件转换为公开属性体。

use core_contracts::sse_event::ServerEvent;
use serde_json::{Map, Value, json};

/// 构造扁平化属性体：payload 展开并附加绑定的 sessionID，订阅范围由日志视图确定。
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
