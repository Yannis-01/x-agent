//! 映射与 trailing-edge 限速。

use super::{Admission, Notification, NotificationScope, Throttler, to_input};
use core_contracts::sse_event::SessionRoutingContext;
use std::time::Duration;

fn input(session: &str, state: &str) -> core_contracts::sse_event::EventAppendInput {
    core_contracts::sse_event::EventAppendInput::new(
        "session.event",
        Some(session.to_owned()),
        serde_json::json!({ "state": state }),
    )
}

#[test]
fn throttler_emits_first_and_defers_intermediate_within_window() {
    let throttler = Throttler::new(Duration::from_millis(120));
    match throttler.admit(&input("s1", "v1")) {
        Admission::Emit(early) => assert_eq!(early.payload["state"], "v1"),
        _ => panic!("first admit must emit immediately"),
    }
    // 窗口内：中间态缓存；首个被限速者触发窗口末定时器。
    match throttler.admit(&input("s1", "v2")) {
        Admission::Deferred {
            deadline: Some(_), ..
        } => {}
        _ => panic!("second admit must defer with a trailing deadline"),
    }
    match throttler.admit(&input("s1", "v3")) {
        Admission::Deferred { deadline: None, .. } => {}
        _ => panic!("timer already armed; no second deadline"),
    }
    // 窗口末必发最新一条——末条状态迁移永不丢。
    let latest = throttler
        .fire("s1")
        .expect("trailing edge must deliver the latest state");
    assert_eq!(latest.payload["state"], "v3");
    assert!(throttler.fire("s1").is_none());
}

#[test]
fn throttler_buckets_by_session() {
    let throttler = Throttler::new(Duration::from_millis(120));
    assert!(matches!(
        throttler.admit(&input("s1", "a")),
        Admission::Emit(_)
    ));
    assert!(matches!(
        throttler.admit(&input("s2", "b")),
        Admission::Emit(_)
    ));
    assert!(matches!(
        throttler.admit(&input("s1", "c")),
        Admission::Deferred { .. }
    ));
    let latest = throttler.fire("s1").expect("s1 trailing");
    assert_eq!(latest.payload["state"], "c");
}

#[test]
fn session_scope_carries_routing_into_payload() {
    let notification = Notification {
        event_type: "task.completed",
        scope: NotificationScope::Session {
            session_id: "s1".to_owned(),
            routing: SessionRoutingContext {
                owner_id: "owner-1".to_owned(),
                directory: "/repo".to_owned(),
            },
        },
        parent_session_id: None,
        payload: serde_json::json!({ "state": "done" }),
    };
    let input = to_input(notification).expect("session scope must resolve");
    assert_eq!(input.session_id.as_deref(), Some("s1"));
    assert_eq!(input.payload["directory"], "/repo");
    assert_eq!(input.payload["ownerID"], "owner-1");
    assert_eq!(input.event_type, "task.completed");
}

#[test]
fn global_scope_requires_registered_vocabulary() {
    let global = |event_type: &'static str| Notification {
        event_type,
        scope: NotificationScope::Global,
        parent_session_id: None,
        payload: serde_json::json!({ "state": "ok" }),
    };
    let registered = to_input(global("session.created"));
    assert!(registered.is_some());
    let unregistered = to_input(global("tool.progress.changed"));
    assert!(
        unregistered.is_none(),
        "未登记全局白名单的纯全局通知必须拒绝"
    );
}
