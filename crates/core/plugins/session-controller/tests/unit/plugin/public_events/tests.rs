//! `session.status` 的注册器声明与信封路由：载荷原样透传，路由由信封外层推导。

use super::*;
use crate::event::status_envelope;
use cordis_plugin_sdk::Event;
use core_domain_events::EventVisibility as EnvelopeVisibility;
use core_runtime_services::public_events::EventVisibility;
use core_wire::events::session::{SessionStatus, SessionStatusIdle, SessionStatusIdleType};

fn idle_status() -> SessionStatus {
    SessionStatus::Idle(SessionStatusIdle {
        field_type: SessionStatusIdleType::Idle,
        running_subagents: None,
    })
}

#[test]
fn status_mapping_declares_the_contract_event_at_instance_level() {
    let mappings = mappings();
    assert_eq!(mappings.len(), 1);
    assert_eq!(mappings[0].outputs(), &["session.status"]);
    assert_eq!(mappings[0].visibility(), EventVisibility::Workspace);
}

#[test]
fn status_envelope_routes_by_session_and_keeps_the_contract_payload() {
    let event = status_envelope("s".into(), idle_status());
    assert_eq!(event.r#type, "session.status");
    assert_eq!(event.r#type, SessionStatusEvent::NAME);
    assert_eq!(event.session_id.as_deref(), Some("s"));
    assert_eq!(event.visibility, EnvelopeVisibility::Public);
    assert!(event.meta.is_empty(), "no parent or tag metadata");
    let payload = serde_json::to_value(&event.properties).unwrap();
    assert_eq!(payload["sessionID"], "s");
    assert_eq!(payload["status"]["type"], "idle");
}
