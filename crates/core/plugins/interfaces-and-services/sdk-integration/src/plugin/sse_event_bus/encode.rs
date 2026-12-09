use super::transform::event_properties;
use agent_event_journal::JournalRecord;
use axum::response::sse::Event as SseEvent;
use serde_json::json;

pub(crate) type EncodeResult = Result<SseEvent, axum::Error>;

pub(crate) fn connected(
    journal: &str,
    workspace: Option<&str>,
    global: bool,
    cursor: &str,
) -> EncodeResult {
    SseEvent::default().event("server.connected").json_data(json!({
        "journalId": journal, "workspace": workspace, "scope": if global { "global" } else { "workspace" }, "cursor": cursor,
    }))
}

pub(crate) fn heartbeat(interval_ms: u64) -> EncodeResult {
    SseEvent::default()
        .event("server.heartbeat")
        .json_data(json!({ "interval_ms": interval_ms }))
}

pub(crate) fn checkpoint(cursor: &str, replay_complete: bool) -> EncodeResult {
    SseEvent::default()
        .event("server.checkpoint")
        .id(cursor)
        .json_data(json!({ "cursor": cursor, "replayComplete": replay_complete }))
}

pub(crate) fn stream_reset(reason: &str, cursor: &str) -> EncodeResult {
    SseEvent::default()
        .event("server.stream_reset")
        .json_data(json!({ "reason": reason, "cursor": cursor }))
}

pub(crate) fn data_event(record: &JournalRecord, cursor: &str, global: bool) -> EncodeResult {
    let payload = json!({ "id": record.event.id, "type": record.event.event_type, "properties": event_properties(&record.event) });
    let data = if global {
        json!({ "workspace": record.workspace, "payload": payload })
    } else {
        payload
    };
    SseEvent::default()
        .event("message")
        .id(cursor)
        .json_data(data)
}
