//! `session.goal.updated` 公开投影的字段与会话路由。

use super::*;
use goal_contracts::{EventSessionGoalUpdatedProperties, EventSessionGoalUpdatedType};

#[test]
fn goal_notification_routes_the_contract_payload() {
    let payload = EventSessionGoalUpdated {
        id: "evt_s_0".into(),
        field_type: EventSessionGoalUpdatedType::SessionGoalUpdated,
        properties: EventSessionGoalUpdatedProperties {
            session_id: "s".into(),
            goal: None,
        },
    };

    let notification = notification(&payload).unwrap();
    assert_eq!(notification.event_type, "session.goal.updated");
    match notification.scope {
        NotificationScope::Session { session_id } => assert_eq!(session_id, "s"),
        _ => panic!("expected a session scope"),
    }
    assert_eq!(notification.parent_session_id, None);
    assert_eq!(notification.payload["sessionID"], "s");
    assert!(notification.payload["goal"].is_null());
}
