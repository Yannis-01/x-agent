use super::super::service::SseEventBusBackend;
use super::EventBus;
use agent_event_journal::EventView;
use core_contracts::sse_event::{EventAppendError, EventAppendInput};

#[test]
fn confirmed_events_are_ordered_and_stored_without_subscribers() {
    let bus = EventBus::new(Default::default()).unwrap();
    let epoch = bus.current_epoch();
    for index in 1..=3 {
        let receipt = bus
            .append(EventAppendInput::new(
                "process.updated",
                None,
                serde_json::json!({"n": index}),
            ))
            .unwrap();
        assert_eq!(receipt.event.id, format!("{epoch}:{index}"));
    }
    let records = bus
        .journal()
        .read(&EventView::global(None), 0, 64)
        .unwrap()
        .records;
    assert_eq!(
        records
            .iter()
            .map(|record| record.event.sequence)
            .collect::<Vec<_>>(),
        vec![1, 2, 3]
    );
}

#[test]
fn incremental_events_share_the_durable_workspace_log() {
    let bus = EventBus::new(Default::default()).unwrap();
    let workspace = "C:/project".to_owned();
    let mut subscriber = bus.subscribe();
    let receipt = bus
        .append_publication(
            Some(workspace.clone()),
            "execution:delta:1".into(),
            time::OffsetDateTime::now_utc().unix_timestamp_nanos() as i64,
            EventAppendInput::new(
                "message.part.delta",
                Some("session-without-sql-row".into()),
                serde_json::json!({"text": "hello"}),
            ),
        )
        .unwrap();
    assert_eq!(subscriber.blocking_recv().unwrap().id, receipt.event.id);
    let replay = bus
        .journal()
        .read(&EventView::workspace(workspace), 0, 64)
        .unwrap();
    assert_eq!(replay.records[0].event.id, receipt.event.id);
    assert!(
        bus.journal()
            .read(&EventView::workspace("C:/other".into()), 0, 64)
            .unwrap()
            .records
            .is_empty()
    );
}

#[test]
fn missing_session_binding_is_rejected_instead_of_becoming_global() {
    let bus = EventBus::new(Default::default()).unwrap();
    assert!(matches!(
        bus.append(EventAppendInput::new(
            "session.updated",
            Some("unknown".into()),
            serde_json::json!({"directory": "C:/project"})
        )),
        Err(EventAppendError::InvalidContext)
    ));
    assert_eq!(bus.journal().position(), 0);
}

#[tokio::test]
async fn retired_bus_rejects_new_events_and_keeps_confirmed_records() {
    let bus = EventBus::new(Default::default()).unwrap();
    bus.append(EventAppendInput::new(
        "process.updated",
        None,
        serde_json::json!({}),
    ))
    .unwrap();
    bus.retire().await;
    assert!(matches!(
        bus.append(EventAppendInput::new(
            "process.updated",
            None,
            serde_json::json!({})
        )),
        Err(EventAppendError::Retired)
    ));
    assert_eq!(bus.journal().position(), 1);
}
