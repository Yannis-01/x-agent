//! 上一个执行租约的缓存不能在同一 Turn 恢复后再次投递。

use super::*;
use codeagent_plugin_sdk_integration::plugin::session_events::QuarantineOutcome;
use codeagent_plugin_session_management::storage::SqliteStore;
use context_management_contracts::services::EventReadService;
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
            source: Arc::new(EventReadService::new(Arc::new(store))),
            session_id: "session".into(),
            after_sequence: 1,
            limit: 10,
            quarantine: Arc::new(|_, _| QuarantineOutcome::NotAllowed),
        },
        pending: vec![
            fact("TurnWaitingApproval", "WaitingApproval", 3),
            fact("TurnApprovalResumed", "Running", 4),
        ]
        .into_iter(),
        durable_poll: Some(Instant::now() + Duration::from_secs(8)),
        live: Some(live),
        public: None,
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
