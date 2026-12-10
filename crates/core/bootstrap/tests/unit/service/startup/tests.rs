//! 推送给客户端的权限事件内容：SDK 要求的字段齐全，并保留内部事件的附加字段。
use super::{
    permission_mode_changed_payload, permission_timeout_payload, task_event_public_payload,
};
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

/// SDV for the public `task.*` payload.
/// # Brief
/// The payload keeps the SDK-aligned fields and drops the in-process `_jobs_*` routing and
/// delivery hints. Tool attributes are passed through as-is.
#[test]
fn sdv_task_payload_keeps_sdk_fields_and_drops_internal_routing() {
    use codeagent_plugin_task_jobs::plugin::jobs::TaskNotificationProperties;
    use task_jobs_contracts::TaskEventRouting;
    let properties = TaskNotificationProperties {
        session_id: "session-1".into(),
        task_id: "sleep_1".into(),
        tool_use_id: Some("call_1".into()),
        status: "completed".into(),
        output_file: String::new(),
        summary: "done".into(),
        usage: None,
        foreground: Some(false),
        cancelled: None,
        // `agent_type` 是 SDK 类型里的已知字段；其他工具自定义字段不在本次断言范围内。
        attributes: [(
            String::from("agent_type"),
            serde_json::json!("general-purpose"),
        )]
        .into_iter()
        .collect(),
        routing: TaskEventRouting {
            parent_session_id: Some("parent-1".into()),
            acknowledged: true,
        },
    };
    let payload = task_event_public_payload(&properties).unwrap();
    assert_eq!(payload["sessionID"], "session-1", "{payload}");
    assert_eq!(payload["task_id"], "sleep_1", "{payload}");
    assert_eq!(payload["status"], "completed", "{payload}");
    assert_eq!(payload["agent_type"], "general-purpose", "{payload}");
    assert!(payload.get(TaskEventRouting::PARENT_FIELD).is_none());
    assert!(payload.get(TaskEventRouting::ACKNOWLEDGED_FIELD).is_none());
    let sdk: core_wire::events::task::EventTaskNotificationProperties =
        serde_json::from_value(payload.clone()).unwrap();
    assert_eq!(
        sdk.status,
        core_wire::events::task::EventTaskNotificationPropertiesStatus::Completed
    );
    assert_eq!(sdk.foreground, Some(false));
}
