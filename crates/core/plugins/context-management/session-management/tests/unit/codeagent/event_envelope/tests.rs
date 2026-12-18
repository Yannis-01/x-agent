//! 统一外层的组装与解包：会话标识写在外层 `session_id`，来源固定为 session-management，
//! 业务属性自身不再带会话。

use context_management_contracts::session::service::SessionClosedEvent;
use context_management_contracts::session::session::{SessionCloseReason, SessionClosedPayload};
use context_management_contracts::{EventEnvelope, SessionEventEnvelope, SessionId};
use cordis_plugin_sdk::Event;

use super::{SOURCE, envelope_for, unpack};

fn closed() -> SessionClosedPayload {
    SessionClosedPayload {
        cwd: None,
        reason: SessionCloseReason::Other,
        parent_session_id: None,
        parent_type: None,
    }
}

#[test]
fn envelope_for_carries_the_session_and_the_fixed_source() {
    let session_id = SessionId::from("11111111-1111-4111-8111-111111111111");
    let envelope: EventEnvelope<SessionClosedPayload> = envelope_for::<SessionClosedEvent, _>(
        &session_id,
        SessionClosedPayload {
            cwd: None,
            reason: SessionCloseReason::UserRequest,
            parent_session_id: None,
            parent_type: None,
        },
    );

    assert_eq!(envelope.session_id(), session_id);
    assert_eq!(envelope.r#type, SessionClosedEvent::NAME);
    assert_eq!(envelope.source.as_deref(), Some(SOURCE));
    assert!(!envelope.uuid.is_empty(), "外层必须带事件标识");
    assert!(!envelope.timestamp.is_empty(), "外层必须带时间戳");

    let (unpacked, properties) = unpack(envelope);
    assert_eq!(unpacked, session_id);
    assert!(properties.cwd.is_none());
    assert_eq!(properties.reason, SessionCloseReason::UserRequest);
}

#[test]
fn consecutive_envelopes_carry_distinct_identifiers() {
    let session_id = SessionId::from("22222222-2222-4222-8222-222222222222");
    let first = envelope_for::<SessionClosedEvent, _>(&session_id, closed());
    let second = envelope_for::<SessionClosedEvent, _>(&session_id, closed());

    assert_ne!(first.uuid, second.uuid, "同一毫秒内连续发布也必须可区分");
}

#[test]
fn envelope_without_a_session_unpacks_to_an_empty_session() {
    let envelope = EventEnvelope::new("id", "type", "ts", closed());

    assert_eq!(envelope.session_id(), SessionId::default());
}
