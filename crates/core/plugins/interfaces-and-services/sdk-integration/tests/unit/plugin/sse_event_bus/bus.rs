//! 通知广播保序、token 定向通道路由与上下文规则。

use super::super::service::SseEventBusBackend;
use super::EventBus;
use core_contracts::sse_event::EventAppendInput;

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
fn streaming_events_broadcast_with_notifications() {
    // /event 契约从来没有 sessionId 定向通道：分片流与通知同走全局广播，
    // 由实例级流按 directory 过滤、客户端按 sessionID 软分流。
    let bus = EventBus::new(Default::default()).expect("bus");
    let mut broadcast_rx = bus.subscribe();
    let mut streaming_rx = bus.subscribe_streaming("s1");
    bus.append(EventAppendInput::new(
        "message.part.delta",
        Some("s1".to_owned()),
        serde_json::json!({ "text": "a", "directory": "/repo" }),
    ))
    .expect("append");
    let event = broadcast_rx.blocking_recv().expect("broadcast event");
    assert_eq!(event.event_type, "message.part.delta");
    assert!(streaming_rx.try_recv().is_err(), "定向通道不再承载分片流");
}

#[test]
fn events_without_directory_broadcast_too() {
    let bus = EventBus::new(Default::default()).expect("bus");
    let mut global = bus.subscribe();
    let mut session = bus.subscribe_streaming("s1");
    for event_type in ["session.event", "message.part.delta"] {
        bus.append(EventAppendInput::new(
            event_type,
            Some("s1".to_owned()),
            serde_json::json!({ "n": 1 }),
        ))
        .expect("directory is optional");
        assert_eq!(
            global.blocking_recv().expect("global event").event_type,
            event_type
        );
    }
    assert!(session.try_recv().is_err());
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
