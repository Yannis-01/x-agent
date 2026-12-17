//! 总线落账层进度重建的单元测试；由 `src/plugin/sse_event_bus/service.rs` 经 `#[path]` 挂入。
//!
//! 信封路径（注册器发布）不携带进程内进度：总线按事件名从落账载荷重建，
//! 实时预览不因迁移断链。

use super::*;
use agent_event_journal::{EventJournal, EventView};
use agent_runtime_contracts::execution_and_scheduling::RunId;
use agent_runtime_contracts::services::execution_and_scheduling::events as ev;
use core_contracts::sse_event::{EnvelopeVisibility, EventAppendInput, PublicEventEnvelope};
use cordis_plugin_sdk::Event as _;
use core_contracts::{SessionId, TurnId};
use std::sync::{Arc, Mutex};

fn now() -> i64 {
    time::OffsetDateTime::now_utc().unix_timestamp_nanos() as i64
}

fn service(journal: &Arc<EventJournal>) -> SseEventBusService {
    let bus = crate::sse_event_bus::EventBus::new(crate::sse_event_bus::EventBusOptions {
        journal: Some(journal.clone()),
        ..Default::default()
    })
    .unwrap();
    let service = SseEventBusService::new(bus).with_catalog(PublicEventCatalog::default());
    service
        .register_catalog(ev::LlmChunkReceivedEvent::NAME, EventVisibility::Workspace)
        .unwrap();
    service
}

#[test]
fn envelope_path_progress_is_reconstructed_from_the_payload() {
    let journal = Arc::new(EventJournal::temporary().unwrap());
    let service = service(&journal);
    let seen: Arc<Mutex<Vec<&'static str>>> = Arc::new(Mutex::new(Vec::new()));
    let recorder = seen.clone();
    assert!(service.bind_progress(move |event| {
        let kind = match event {
            AcceptedProgress::Chunk(_) => "chunk",
            AcceptedProgress::Block(_) => "block",
            AcceptedProgress::ToolCompleted(_) => "tool_completed",
            AcceptedProgress::ToolProgress(_) => "tool_progress",
        };
        recorder.lock().unwrap().push(kind);
    }));
    let chunk = ev::LlmChunkReceived {
        session_id: SessionId::from("s"),
        run_id: RunId::from("r"),
        turn_id: TurnId::from("t"),
        message_id: "msg-1".into(),
        part_id: "prt_0".into(),
        field: ev::LlmChunkField::Text,
        chunk: "你".into(),
        display_delta: None,
    };
    let envelope = PublicEventEnvelope::new(
        "0192f0a1-7c3b-7cc8-9d2e-5a4f1b0c8e21",
        ev::LlmChunkReceivedEvent::NAME,
        "2026-12-17T00:00:00.000Z",
        serde_json::to_value(&chunk).unwrap(),
    )
    .with_visibility(EnvelopeVisibility::Public)
    .with_session_id("s");
    service
        .accept_sync(
            Some("/w".into()),
            "0192f0a1-7c3b-7cc8-9d2e-5a4f1b0c8e21:s".into(),
            now(),
            EventAppendInput::from_envelope(envelope),
        )
        .unwrap();
    assert_eq!(*seen.lock().unwrap(), vec!["chunk"]);
}

/// 非进度事件不做重建：提交回调不触发，也不影响落账。
#[test]
fn non_progress_envelopes_do_not_invoke_the_progress_handler() {
    let journal = Arc::new(EventJournal::temporary().unwrap());
    let service = service(&journal);
    service
        .register_catalog("todo.updated", EventVisibility::Workspace)
        .unwrap();
    let seen: Arc<Mutex<Vec<&'static str>>> = Arc::new(Mutex::new(Vec::new()));
    let recorder = seen.clone();
    assert!(service.bind_progress(move |event| {
        let kind = match event {
            AcceptedProgress::Chunk(_) => "chunk",
            AcceptedProgress::Block(_) => "block",
            AcceptedProgress::ToolCompleted(_) => "tool_completed",
            AcceptedProgress::ToolProgress(_) => "tool_progress",
        };
        recorder.lock().unwrap().push(kind);
    }));
    let envelope = PublicEventEnvelope::new(
        "0192f0a1-7c3b-7cc8-9d2e-5a4f1b0c8e22",
        "todo.updated",
        "2026-12-17T00:00:00.001Z",
        serde_json::json!({"todos": []}),
    )
    .with_visibility(EnvelopeVisibility::Public)
    .with_session_id("s");
    service
        .accept_sync(
            Some("/w".into()),
            "0192f0a1-7c3b-7cc8-9d2e-5a4f1b0c8e22:s".into(),
            now(),
            EventAppendInput::from_envelope(envelope),
        )
        .unwrap();
    assert_eq!(journal.read(&EventView::workspace("/w".into()), 0, 8).unwrap().records.len(), 1);
    assert!(seen.lock().unwrap().is_empty());
}
