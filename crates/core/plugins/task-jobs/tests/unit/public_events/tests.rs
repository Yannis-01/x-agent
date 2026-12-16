//! 来源事实的字段与绑定边界；兼容字段转换由发送插件的回归覆盖。
use super::{task_event_public_payload, task_notification_payload};

/// SDV for the public `task.*` payload.
/// # Brief
/// The payload keeps the SDK-aligned fields and drops the in-process `_jobs_*` routing and
/// delivery hints. Tool attributes are passed through as-is.
#[test]
fn sdv_task_payload_keeps_sdk_fields_and_drops_internal_routing() {
    use crate::plugin::jobs::TaskNotificationProperties;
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
        settled_at_ms: None,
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

/// SDV for started-only attributes.
/// # Brief
/// `parent_agent_id` 只在 `task.started` 上声明。同一份登记属性同时进入 started 与 notification，
/// 因此终态事件的公开投影必须把它剥掉，其余属性原样保留，剥完仍能被 SDK 类型严格解析。
#[test]
fn sdv_started_only_attributes_survive_only_the_started_projection() {
    use crate::plugin::jobs::{TaskNotificationProperties, TaskStartedProperties};
    use task_jobs_contracts::TaskEventRouting;

    let attributes = || {
        [
            (
                String::from("agent_type"),
                serde_json::json!("general-purpose"),
            ),
            (String::from("parent_agent_id"), serde_json::json!("lead")),
        ]
        .into_iter()
        .collect::<serde_json::Map<String, serde_json::Value>>()
    };

    let started = TaskStartedProperties {
        session_id: "session-1".into(),
        task_id: "explore_1".into(),
        description: "review".into(),
        tool_use_id: None,
        task_type: None,
        turn_id: None,
        is_resume: None,
        attributes: attributes(),
        routing: TaskEventRouting {
            parent_session_id: Some("parent-1".into()),
            acknowledged: false,
        },
    };
    let payload = task_event_public_payload(&started).unwrap();
    assert_eq!(
        payload["parent_agent_id"], "lead",
        "the started event declares the attribute: {payload}"
    );
    assert_eq!(payload["agent_type"], "general-purpose", "{payload}");

    let notification = TaskNotificationProperties {
        session_id: "session-1".into(),
        task_id: "explore_1".into(),
        tool_use_id: None,
        status: "completed".into(),
        output_file: String::new(),
        summary: "done".into(),
        usage: None,
        foreground: Some(false),
        cancelled: None,
        settled_at_ms: Some(1_700_000_000_000),
        attributes: attributes(),
        routing: TaskEventRouting {
            parent_session_id: Some("parent-1".into()),
            acknowledged: true,
        },
    };
    let payload = task_notification_payload(&notification).unwrap();
    assert!(
        payload.get("parent_agent_id").is_none(),
        "the terminal event does not declare it: {payload}"
    );
    assert!(
        payload.get(crate::plugin::jobs::SETTLED_AT_FIELD).is_none(),
        "the settlement mark is stripped from the public projection: {payload}"
    );
    assert_eq!(payload["agent_type"], "general-purpose", "{payload}");
    let sdk: core_wire::events::task::EventTaskNotificationProperties =
        serde_json::from_value(payload).unwrap();
    assert_eq!(sdk.agent_type.as_deref(), Some("general-purpose"));
}
