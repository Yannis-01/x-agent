//! 来源事实的字段与绑定边界；兼容字段转换由发送插件的回归覆盖。
use super::task_event_public_payload;

#[path = "event_attribution.rs"]
mod event_attribution;

#[path = "permission_routing.rs"]
mod permission_routing;

#[path = "queue_projection.rs"]
mod queue_projection;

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
