//! Offline confirmation of operator repairs to quarantined sessions.

use crate::{
    storage::{SessionRecovery, SqliteStore, StorageError},
    turn_storage::SNAPSHOT_SCHEMA_VERSION,
};
use std::io;

/// Validate the request before the host takes the instance lock or opens storage.
pub fn validate_identity(session_id: &str, expected_revision: i64) -> io::Result<()> {
    if session_id.trim().is_empty()
        || session_id.contains(':')
        || session_id.chars().any(char::is_control)
        || expected_revision <= 0
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid Session recovery identity",
        ));
    }
    Ok(())
}

/// Verify the primary and confirm the requested repair while the host holds the instance lock.
pub fn confirm_repair(
    store: &SqliteStore,
    session_id: &str,
    expected_revision: i64,
) -> io::Result<SessionRecovery> {
    store
        .validate_integrity()
        .and_then(|()| store.validate_turn_queue())
        .map_err(io::Error::other)?;
    store
        .repair_session_recovery(session_id, expected_revision, SNAPSHOT_SCHEMA_VERSION)
        .map_err(|error| match error {
            StorageError::NotFound(_) => {
                io::Error::new(io::ErrorKind::NotFound, "Session recovery record not found")
            }
            StorageError::Conflict(_) | StorageError::TurnConflict => io::Error::new(
                io::ErrorKind::InvalidInput,
                "Session recovery revision changed",
            ),
            StorageError::Recovery(_) => io::Error::new(
                io::ErrorKind::InvalidData,
                "Session remains blocked because verification failed",
            ),
            _ => io::Error::other(error),
        })
}
