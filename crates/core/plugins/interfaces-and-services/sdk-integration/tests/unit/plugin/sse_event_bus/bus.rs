//! 通知广播保序、token 定向通道路由与上下文规则。

use super::{EventBus, EventBusOptions};
use core_contracts::sse_event::{EventAppendError, EventAppendInput};
use super::super::service::SseEventBusBackend;

#[test]
fn broadcast_is_strictly_ordered_by_sequence() {
    let bus = EventBus::new(Default::default()).expect("bus");
    assert_eq!(bus.current_event_id(), "evt_0");
    let mut receiver = bus.subscribe();
    for index in 0..3 {
        bus.append(EventAppendInput::new(
            "session.event",
            None,
            serde_json::json!({ "n": index }),
        ))
        .expect("append");
    }
    let mut sequences = Vec::new();
    for expected in 1..=3 {
        let event = receiver.blocking_recv().expect("event");
        assert_eq!(event.id, format!("evt_{expected}"));
        sequences.push(event.sequence);
    }
    assert_eq!(bus.current_event_id(), "evt_3");
    assert_eq!(sequences, vec![1, 2, 3], "广播必须严格按号有序");
}

#[test]
fn streaming_events_route_to_session_channel_only() {
    let bus = EventBus::new(Default::default()).expect("bus");
    let mut broadcast_rx = bus.subscribe();
    let mut streaming_rx = bus.subscribe_streaming("s1");
    bus.append(EventAppendInput::new(
        "message.part.delta",
        Some("s1".to_owned()),
        serde_json::json!({ "text": "a" }),
    ))
    .expect("append");
    let event = streaming_rx.blocking_recv().expect("streaming event");
    assert_eq!(event.event_type, "message.part.delta");
    assert!(broadcast_rx.try_recv().is_err(), "流式增量不得进入全局广播");
}

#[test]
fn require_source_context_rejects_session_events_without_routing() {
    let bus = EventBus::new(EventBusOptions {
        require_source_context: true,
    })
    .expect("bus");
    let missing = bus.append(EventAppendInput::new(
        "session.event",
        Some("s1".to_owned()),
        serde_json::json!({ "n": 1 }),
    ));
    assert!(matches!(missing, Err(EventAppendError::InvalidContext)));
    let routed = bus.append(EventAppendInput::new(
        "session.event",
        Some("s1".to_owned()),
        serde_json::json!({ "n": 1, "directory": "/repo", "ownerID": "owner-1" }),
    ));
    assert!(routed.is_ok());
}

#[test]
fn session_fact_event_type_set_matches_streaming_lanes() {
    // token 专线词汇与事实通告词汇互不相交：映射翻译只在通知层发生。
    let streaming = core_contracts::sse_event::is_streaming_event_type("message.part.delta");
    assert!(streaming);
    assert!(!core_contracts::sse_event::is_streaming_event_type(
        "session.event"
    ));
}
