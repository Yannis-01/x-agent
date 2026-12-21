//! 排队区事件的对外投影：快照与消费事实转成 `session.queued_command_*` 通知。
use crate::service::public_events::catalog_for;
use agent_event_journal::{EventJournal, EventView};
use agent_runtime_contracts::services::execution_and_scheduling::events::{
    EventEnvelope, EventVisibility, SOURCE,
};
use codeagent_plugin_sdk_integration::plugin::sdk_event_adapter::adapt_public_event;
use codeagent_plugin_sdk_integration::sse_event_bus::{
    EventBusOptions, SseEventBusConfig, SseEventBusPlugin,
};
use codeagent_plugin_session_state::public_event_mappings;
use session_state_contracts::{
    QueueConsumed, QueueConsumedEvent, QueueSnapshot, QueueSnapshotEvent, QueuedInput,
};
// State 沿用原先的队列事件名和信封。
use cordis_rs::Event;
use core_runtime_services::event_scopes::{
    EventScopesService, SessionVisibility, normalize_workspace,
};
use std::sync::Arc;

/// 排队区里的一条输入。
fn queued_input(submission_id: &str, text: &str, queued_at_ms: u64) -> QueuedInput {
    QueuedInput {
        submission_id: submission_id.into(),
        text: text.into(),
        queued_at_ms,
    }
}

/// 按发布方的做法构造事件外层：来源固定 agent-runtime，会话写在会话字段里。
fn envelope<P>(event_type: &str, session_id: &str, properties: P) -> EventEnvelope<P> {
    EventEnvelope::new(
        if event_type == QueueSnapshotEvent::NAME {
            "0192f0a1-7c3b-7cc8-9d2e-5a4f1b0c8e21"
        } else {
            "0192f0a1-7c3b-7cc8-9d2e-5a4f1b0c8e22"
        },
        event_type,
        "2026-12-12T00:00:00.000Z",
        properties,
    )
    .with_source(SOURCE)
    .with_visibility(EventVisibility::Public)
    .with_session_id(session_id)
}

/// SDV for the queue event projection.
/// # Brief
/// A queue snapshot and a queue consumption from the runtime reach the client as
/// `session.queued_command_snapshot` / `session.queued_command_consumed`, routed to the session
/// and carrying the `core-wire` properties: `commandUuid` from the submission id, `inputType`
/// fixed to `prompt`, and millisecond `queuedAt` values.
#[tokio::test]
async fn queue_events_project_into_queued_command_notifications() {
    let runtime = cordis_rs::Runtime::new(tokio::runtime::Handle::current());
    let context = runtime.context();
    let mappings = public_event_mappings();
    let owner = context
        .plugin(crate::service::event_scopes::EventScopesPlugin, ())
        .await
        .unwrap();
    owner.ready().await.unwrap();
    let scopes = context
        .get::<EventScopesService>()
        .unwrap()
        .call(|service, _| service.clone())
        .unwrap();
    let journal = Arc::new(EventJournal::temporary().unwrap());
    let bridge = context
        .plugin(
            SseEventBusPlugin,
            SseEventBusConfig {
                catalog: catalog_for(&mappings).unwrap(),
                output: None,
                scopes: Some(Arc::new(scopes.clone())),
                options: EventBusOptions {
                    journal: Some(journal.clone()),
                    ..Default::default()
                },
            },
        )
        .await
        .unwrap();
    bridge.ready().await.unwrap();
    let adapter = context
        .plugin(
            super::super::PublicEventAdaptersPlugin,
            codeagent_plugin_sdk_integration::plugin::public_events::PublicEventAdapterConfig {
                mappings,
            },
        )
        .await
        .unwrap();
    adapter.ready().await.unwrap();
    let workspace = normalize_workspace(
        &std::env::temp_dir()
            .join("sse-queue-projection")
            .to_string_lossy(),
    )
    .unwrap();
    let _bound = scopes.0.bind_session("session-1", &workspace, 1, SessionVisibility::Public).unwrap();

    context
        .parallel::<QueueSnapshotEvent>(envelope(
            QueueSnapshotEvent::NAME,
            "session-1",
            QueueSnapshot {
                session_id: "session-1".into(),
                queue: vec![
                    queued_input("cmd-1", "first", 100),
                    queued_input("cmd-2", "second", 200),
                ],
            },
        ))
        .await
        .unwrap();
    context
        .parallel::<QueueConsumedEvent>(envelope(
            QueueConsumedEvent::NAME,
            "session-1",
            QueueConsumed {
                session_id: "session-1".into(),
                items: vec![queued_input("cmd-1", "first", 100)],
            },
        ))
        .await
        .unwrap();

    let records = journal
        .read(&EventView::workspace(workspace), 0, 64)
        .unwrap()
        .records;
    assert_eq!(records.len(), 2, "both queue events reach the journal");
    let (kind, snapshot) = adapt_public_event(records[0].envelope.as_ref().unwrap()).unwrap();
    assert_eq!(kind, "session.queued_command_snapshot");
    assert_eq!(records[0].event.session_id.as_deref(), Some("session-1"));
    assert_eq!(snapshot["sessionID"], "session-1", "{}", snapshot);
    let queue = snapshot["queue"].as_array().unwrap();
    assert_eq!(queue.len(), 2, "{}", snapshot);
    assert_eq!(queue[0]["commandUuid"], "cmd-1");
    assert_eq!(queue[0]["text"], "first");
    assert_eq!(queue[0]["inputType"], "prompt");
    assert_eq!(queue[0]["queuedAt"], 100.0);
    assert_eq!(queue[1]["commandUuid"], "cmd-2");

    let (kind, consumed) = adapt_public_event(records[1].envelope.as_ref().unwrap()).unwrap();
    assert_eq!(kind, "session.queued_command_consumed");
    assert_eq!(records[1].event.session_id.as_deref(), Some("session-1"));
    assert_eq!(consumed["sessionID"], "session-1", "{}", consumed);
    assert_eq!(
        consumed["commandUuids"],
        serde_json::json!(["cmd-1"]),
        "{}",
        consumed
    );
    assert_eq!(
        consumed["texts"],
        serde_json::json!(["first"]),
        "{}",
        consumed
    );
    assert_eq!(
        consumed["queuedAts"],
        serde_json::json!([100.0]),
        "{}",
        consumed
    );
}
