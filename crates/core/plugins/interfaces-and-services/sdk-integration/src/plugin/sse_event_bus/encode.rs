use axum::response::sse::Event as SseEvent;
use sdk_integration_contracts::services::sse_output::{SseOutputFrame, SseWireFrame};
use serde_json::json;
use std::io;

pub(crate) fn standard(frame: &SseOutputFrame) -> SseWireFrame {
    let (event, data) = match frame {
        SseOutputFrame::Data { event, .. } => (
            event.r#type.clone(),
            serde_json::to_value(event).expect("JSON envelope serializes"),
        ),
        SseOutputFrame::Connected {
            journal_id,
            workspace,
            global,
            cursor,
            ..
        } => (
            "server.connected".into(),
            json!({"journalId": journal_id, "workspace": workspace,
                "scope": if *global { "global" } else { "workspace" }, "cursor": cursor}),
        ),
        SseOutputFrame::Heartbeat { interval_ms } => (
            "server.heartbeat".into(),
            json!({"interval_ms": interval_ms}),
        ),
        SseOutputFrame::Checkpoint {
            cursor,
            replay_complete,
        } => (
            "server.checkpoint".into(),
            json!({"cursor": cursor, "replayComplete": replay_complete}),
        ),
        SseOutputFrame::Reset { reason, cursor, .. } => (
            "server.stream_reset".into(),
            json!({"reason": reason, "cursor": cursor}),
        ),
    };
    SseWireFrame { event, data }
}

pub(crate) fn frame(
    wire: SseWireFrame,
    cursor: Option<&str>,
    max_bytes: usize,
) -> Result<SseEvent, io::Error> {
    if wire.event.is_empty() || wire.event.contains(['\n', '\r', '\0']) {
        return Err(io::Error::other("invalid SSE event type"));
    }
    let data = serde_json::to_string(&wire.data).map_err(io::Error::other)?;
    let size = wire.event.len() + data.len() + 16 + cursor.map_or(0, |id| 5 + id.len());
    if size > max_bytes {
        return Err(io::Error::new(
            io::ErrorKind::FileTooLarge,
            "event exceeds SSE frame budget",
        ));
    }
    let mut event = SseEvent::default().event(wire.event);
    if let Some(cursor) = cursor {
        event = event.id(cursor);
    }
    Ok(event.data(data))
}
