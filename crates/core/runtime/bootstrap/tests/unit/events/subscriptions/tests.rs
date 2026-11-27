//! 上一个执行租约的缓存不能在同一 Turn 恢复后再次投递。

use super::*;
use codeagent_plugin_session_management::storage::SqliteStore;
use core_contracts::{CallContext, ToolProgressPhase};

#[tokio::test]
async fn resume_delivers_new_preview_without_replaying_the_waiting_attempt() {
    let hub = super::super::TransientHub::default();
    let live = hub.subscribe("owner".into(), "session".into());
    let mut call = CallContext::new(
        "request".into(),
        "trace".into(),
        std::time::Instant::now() + Duration::from_secs(10),
        "owner".into(),
    );
    call.session_id = Some("session".into());
    call.turn_id = Some("turn".into());
    let earlier = hub.bind(&mut call, 2).unwrap();
    call.emit_tool_progress("save_artifact", ToolProgressPhase::ApprovalRequired);
    drop(earlier);
    let _resumed = hub.bind(&mut call, 4).unwrap();
    call.emit_token("new attempt");

    let store = SqliteStore::open_in_memory().unwrap();
    let mut subscription = Subscription {
        reader: EventReader {
            source: Arc::new(store.clone()),
            store,
            session_id: "session".into(),
            after_sequence: 1,
            limit: 10,
            can_quarantine: true,
        },
        pending: vec![
            fact("TurnWaitingApproval", "WaitingApproval", 3),
            fact("TurnApprovalResumed", "Running", 4),
        ]
        .into_iter(),
        durable_poll: Some(Instant::now() + Duration::from_secs(8)),
        live: Some(live),
        attempts: AttemptBoundaries::default(),
        ended: false,
    };
    for name in ["TurnWaitingApproval", "TurnApprovalResumed"] {
        assert!(
            matches!(subscription.next_event().await.unwrap(), StreamFrame::Durable(event) if event.event_type == name)
        );
    }
    let frame = timeout(Duration::from_secs(2), subscription.next_event())
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(frame, StreamFrame::Transient(frame) if frame.event_type() == "Token"));
    assert_eq!(subscription.reader.after_sequence, 4);
}

#[tokio::test]
async fn sse_counts_only_successfully_encoded_durable_frames() {
    let backlog = EventBacklog::default();
    let connection = event_connections::connect(Transport::Sse, Some(&backlog), "session", 4);
    let pending = || {
        backlog
            .observe(|_| Ok(vec![Some(12)]))
            .unwrap()
            .sse
            .pending_durable_events
    };
    assert_eq!(pending(), 8);
    let event = fact("TurnCompleted", "Completed", 7);
    assert!(observed_sse_event(&connection, Ok(StreamFrame::Durable(Box::new(event)))).is_ok());
    assert_eq!(pending(), 5);

    let invalid = fact("bad\nevent", "Completed", 10);
    assert!(observed_sse_event(&connection, Ok(StreamFrame::Durable(Box::new(invalid)))).is_err());
    let hub = super::super::TransientHub::default();
    let mut live = hub.subscribe("owner".into(), "session".into());
    let mut context = CallContext::new(
        "request".into(),
        "trace".into(),
        std::time::Instant::now() + Duration::from_secs(2),
        "owner".into(),
    );
    context.session_id = Some("session".into());
    context.turn_id = Some("turn".into());
    let _lease = hub.bind(&mut context, 8).unwrap();
    context.emit_token("实时信号");
    let frame = timeout(Duration::from_secs(2), live.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(observed_sse_event(&connection, Ok(StreamFrame::Transient(frame))).is_ok());
    assert_eq!(pending(), 5);

    drop(connection);
    assert_eq!(
        backlog
            .observe(|_| panic!("断开后不查询"))
            .unwrap()
            .sse
            .active_connections,
        0
    );
}

fn fact(event_type: &str, state: &str, version: i64) -> EventView {
    EventView {
        cursor: format!("session:{version}"),
        event_id: format!("turn:state:{version}"),
        event_type: event_type.into(),
        event_version: 1,
        session_id: "session".into(),
        turn_id: Some("turn".into()),
        sequence: version,
        durability: "durable",
        payload_json: Some(
            serde_json::json!({ "state": state, "state_version": version }).to_string(),
        ),
        payload_digest: String::new(),
        occurred_at: "2026-11-23T00:00:00Z".into(),
    }
}
