use crate::{ErrorResponse, ServerState};
use agent_event_journal::EventView;
use axum::{
    Json,
    http::{StatusCode, header},
    response::{IntoResponse, Response},
};
use context_management_contracts::session::ListSessionsParams;
use core_wire::responses::event::{
    EventSnapshot, EventSnapshotSession, EventSnapshotSessionTime, EventSnapshotState,
};

pub(super) async fn snapshot(state: ServerState, workspace: String) -> Response {
    let Some(bus) = state.sse_event_bus() else {
        return unavailable();
    };
    let Some(sessions) = state.session_service() else {
        return unavailable();
    };
    let journal = bus.journal();
    let cursor = journal.cursor(&EventView::workspace(workspace.clone()), journal.position());
    let result = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        sessions.api.list_sessions(ListSessionsParams {
            directory: Some(workspace.clone().into()),
            limit: Some(1001),
            ..Default::default()
        }),
    )
    .await;
    let records = match result {
        Ok(Ok(records)) if records.len() <= 1000 => records,
        Ok(Ok(_)) => {
            return (
                StatusCode::PAYLOAD_TOO_LARGE,
                Json(ErrorResponse::new(
                    "snapshot_too_large",
                    "use paginated session queries to reconcile this workspace",
                    false,
                )),
            )
                .into_response();
        }
        _ => return unavailable(),
    };
    // Match the typed wire contract while preserving the existing snapshot fields and nulls.
    let sessions = records
        .into_iter()
        .map(|session| EventSnapshotSession {
            session_id: session.info.id.as_str().to_owned(),
            directory: session.info.directory.to_string_lossy().into_owned(),
            title: session.title,
            tag: session.tag,
            metadata: session.metadata.into_iter().collect(),
            time: EventSnapshotSessionTime {
                created: session.info.time.created,
                updated: session.info.time.updated,
            },
            parent_id: session
                .info
                .parent_id
                .map(|parent_id| parent_id.as_str().to_owned()),
        })
        .collect();
    let snapshot = EventSnapshot {
        schema_version: 2,
        source: "session-service".into(),
        workspace,
        journal_id: journal.identity().to_owned(),
        cursor,
        state: EventSnapshotState { sessions },
        reconcile: ["messages", "permissions", "questions"]
            .map(String::from)
            .into(),
    };
    let bytes = match serde_json::to_vec(&snapshot) {
        Ok(bytes) if bytes.len() <= 4 * 1024 * 1024 => bytes,
        _ => {
            return (
                StatusCode::PAYLOAD_TOO_LARGE,
                Json(ErrorResponse::new(
                    "snapshot_too_large",
                    "use paginated session queries to reconcile this workspace",
                    false,
                )),
            )
                .into_response();
        }
    };
    (
        [
            (header::CACHE_CONTROL, "no-store"),
            (header::CONTENT_TYPE, "application/json"),
        ],
        bytes,
    )
        .into_response()
}

fn unavailable() -> Response {
    (
        StatusCode::SERVICE_UNAVAILABLE,
        Json(ErrorResponse::new(
            "unavailable",
            "business snapshot provider is unavailable",
            true,
        )),
    )
        .into_response()
}
