//! Snapshot capture policy for drained sessions at service shutdown.

use crate::{storage::SqliteStore, turn_storage::SNAPSHOT_SCHEMA_VERSION};
use context_management_contracts::{SnapshotCapture, SnapshotCaptureRequest, SnapshotTrigger};
use std::io;

/// Capture each session at its committed head using the selected snapshot backend.
///
/// The caller drains writers and holds the instance lock. A per-session failure
/// does not stop the remaining captures. The first failure is returned.
pub fn capture_shutdown_snapshots(
    store: &SqliteStore,
    capture: &dyn SnapshotCapture,
) -> io::Result<()> {
    let now = store.current_utc_timestamp().map_err(io::Error::other)?;
    let mut first_error = None;
    for session in store.list_session_ids().map_err(io::Error::other)? {
        let result = (|| {
            let head = store
                .event_head(&session)
                .map_err(|error| ("event_head", io::Error::other(error)))?
                .unwrap_or_default();
            let snapshot_id = format!("shutdown:{session}:{head}");
            capture
                .capture(SnapshotCaptureRequest {
                    session_id: &session,
                    snapshot_id: &snapshot_id,
                    schema_version: SNAPSHOT_SCHEMA_VERSION,
                    trigger: SnapshotTrigger::Shutdown,
                    created_at: &now,
                })
                .map_err(|error| {
                    (
                        crate::diagnostics::snapshot_error_type(error),
                        io::Error::other(error),
                    )
                })
        })();
        if let Err((error_type, error)) = result {
            agent_telemetry::event!(Warn, "final session snapshot failed");
            tracing::warn!(
                session_id = session.as_str(),
                "error.type" = error_type,
                "final session snapshot failed"
            );
            first_error.get_or_insert(error);
        }
    }
    first_error.map_or(Ok(()), Err)
}
