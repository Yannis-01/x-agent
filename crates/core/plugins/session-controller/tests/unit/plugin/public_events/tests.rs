//! `session.status` 公开投影的字段与会话路由。

use super::*;
use core_wire::events::session::{
    EventSessionStatusProperties, EventSessionStatusType, SessionStatus, SessionStatusIdle,
    SessionStatusIdleType,
};

#[test]
fn status_notification_routes_the_contract_payload() {
    let payload = EventSessionStatus {
        id: "evt_s_0".into(),
        field_type: EventSessionStatusType::SessionStatus,
        properties: EventSessionStatusProperties {
            session_id: "s".into(),
            status: SessionStatus::Idle(SessionStatusIdle {
                field_type: SessionStatusIdleType::Idle,
                running_subagents: None,
            }),
            permission_mode: None,
            stash_status: None,
        },
    };

    let notification = notification(&payload).unwrap();
    assert_eq!(notification.event_type, "session.status");
    match notification.scope {
        NotificationScope::Session { session_id } => assert_eq!(session_id, "s"),
        _ => panic!("expected a session scope"),
    }
    assert_eq!(notification.parent_session_id, None);
    assert_eq!(notification.payload["sessionID"], "s");
    assert_eq!(notification.payload["status"]["type"], "idle");
}
