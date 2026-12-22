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
    wire: &SseWireFrame,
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
    let mut event = SseEvent::default().event(&wire.event);
    if let Some(cursor) = cursor {
        event = event.id(cursor);
    }
    Ok(event.data(data))
}

/// Attach transport metadata only to a projected SDK data envelope. An optional
/// extension must never push an otherwise deliverable event over its budget.
pub(super) fn traced_frame(
    mut wire: SseWireFrame,
    global: bool,
    parent: &str,
    cursor: Option<&str>,
    max_bytes: usize,
) -> Result<SseEvent, io::Error> {
    let Some(parent) = agent_observation::TraceParent::parse(parent) else {
        return frame(&wire, cursor, max_bytes);
    };
    if let Some(object) = payload(&mut wire, global)
        && object.contains_key("id")
        && !object.contains_key("metadata")
    {
        let metadata = core_wire::events::sse::SseTraceMetadata {
            traceparent: parent.to_string(),
            tracestate: None,
            session_id: None,
            operation_id: None,
            turn_id: None,
            agent_id: None,
        };
        object.insert("metadata".into(), json!(metadata));
        let result = frame(&wire, cursor, max_bytes);
        if !matches!(&result, Err(error) if error.kind() == io::ErrorKind::FileTooLarge) {
            return result;
        }
        if let Some(object) = payload(&mut wire, global) {
            object.remove("metadata");
        }
    }
    frame(&wire, cursor, max_bytes)
}

fn payload(
    wire: &mut SseWireFrame,
    global: bool,
) -> Option<&mut serde_json::Map<String, serde_json::Value>> {
    let data = if global {
        wire.data.get_mut("payload")?
    } else {
        &mut wire.data
    };
    data.as_object_mut()
}
