//! 可信本机运维在实例锁内复验已修复的 Session。

use super::{
    backup_catalog::plain_directory, backup_recovery::open_present_primary, lock_data_dir,
};
use crate::persistence::SNAPSHOT_SCHEMA_VERSION;
use codeagent_plugin_session_management::storage::{SessionRecovery, StorageError};
use std::{io, path::Path};

/// 命令只确认修复结果。SQLite 针对精确 Session 和恢复修订复验后才解除隔离。
pub fn confirm_local_session_recovery(
    data_dir: &Path,
    session_id: &str,
    expected_revision: i64,
) -> io::Result<SessionRecovery> {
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
    let data_dir = std::path::absolute(data_dir)?;
    if !plain_directory(&data_dir)? {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            "service data directory is unavailable",
        ));
    }
    let _lock = lock_data_dir(&data_dir)
        .map_err(|error| io::Error::new(error.kind(), "data directory is in use or unavailable"))?;
    let store = open_present_primary(
        &data_dir.join("db/codeagent.sqlite"),
        1,
        &data_dir.join("backups"),
    )?;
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
