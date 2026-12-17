//! 可信本机运维在实例锁内复验已修复的 Session。

use super::{
    backup_catalog::plain_directory, backup_recovery::open_present_primary, lock_data_dir,
};
use codeagent_plugin_session_management::{session_recovery, storage::SessionRecovery};
use std::{io, path::Path};

/// 命令只确认修复结果。SQLite 针对精确 Session 和恢复修订复验后才解除隔离。
pub fn confirm_local_session_recovery(
    data_dir: &Path,
    session_id: &str,
    expected_revision: i64,
) -> io::Result<SessionRecovery> {
    session_recovery::validate_identity(session_id, expected_revision)?;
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
    session_recovery::confirm_repair(&store, session_id, expected_revision)
}
