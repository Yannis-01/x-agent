//! 推送给客户端的权限事件内容：SDK 要求的字段齐全，并保留内部事件的附加字段。
use super::{permission_mode_changed_payload, permission_timeout_payload};
use codeagent_plugin_permission::contracts::services::permission::events::{
    PermissionModeChangedProperties, PermissionTimeoutProperties,
};
use serde_json::Value;

fn without(payload: &Value, extra: [&str; 3]) -> Value {
    let mut sdk_only = payload.clone();
    for key in extra {
        sdk_only.as_object_mut().unwrap().remove(key);
    }
    sdk_only
}

/// SDV for the timeout event payload.
/// # Brief
/// The payload carries the SDK `requestId` and `reason`, keeps the internal `requestID`,
/// `sessionID` and `timestamp`, and parses as the SDK type once the internal fields are removed.
#[test]
fn sdv_timeout_payload_has_sdk_fields_and_keeps_internal_ones() {
    let properties = PermissionTimeoutProperties {
        timestamp: 7,
        session_id: "s".into(),
        request_id: "r-1".into(),
        reason: "wait timed out".into(),
    };
    let payload = permission_timeout_payload(&properties).unwrap();
    assert_eq!(payload["requestId"], "r-1", "{payload}");
    assert_eq!(payload["reason"], "wait timed out", "{payload}");
    assert_eq!(payload["requestID"], "r-1", "{payload}");
    assert_eq!(payload["sessionID"], "s", "{payload}");
    assert_eq!(payload["timestamp"], 7, "{payload}");
    let sdk: core_wire::events::permission::EventPermissionTimeoutProperties =
        serde_json::from_value(without(&payload, ["requestID", "sessionID", "timestamp"])).unwrap();
    assert_eq!(sdk.request_id, "r-1");
}

/// SDV for the mode changed event payload.
/// # Brief
/// The payload carries the SDK `sessionID`, `mode`, `available` and `unavailableReason`, keeps
/// the internal `timestamp`, and parses as the SDK type once the timestamp is removed.
#[test]
fn sdv_mode_changed_payload_has_sdk_fields_and_keeps_timestamp() {
    let properties = PermissionModeChangedProperties {
        timestamp: 9,
        session_id: "s".into(),
        mode: "plan".into(),
        available: false,
        unavailable_reason: Some("mode retired".into()),
    };
    let payload = permission_mode_changed_payload(&properties).unwrap();
    assert_eq!(payload["sessionID"], "s", "{payload}");
    assert_eq!(payload["mode"], "plan", "{payload}");
    assert_eq!(payload["available"], false, "{payload}");
    assert_eq!(payload["unavailableReason"], "mode retired", "{payload}");
    assert_eq!(payload["timestamp"], 9, "{payload}");
    let sdk: core_wire::events::permission::EventPermissionModeChangedProperties =
        serde_json::from_value(without(&payload, ["timestamp", "", ""])).unwrap();
    assert_eq!(sdk.mode, "plan");
    assert_eq!(sdk.available, Some(false));
}

#[path = "event_attribution.rs"]
mod event_attribution;

