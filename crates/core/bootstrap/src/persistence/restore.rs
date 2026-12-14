//! 从已验证的 SQLite 事实重建宿主应用协调器。
//!
//! 扫描、启动同步、摘要和持久状态名解析已归入会话管理插件。这里只剩
//! 把插件返回的已恢复队列写入宿主 `mock_runtime::application::AppState`。
//!
//! 进一步迁移需要契约化一个原始队列恢复端口：接收会话列表和
//! `(session_id, turn_id, TurnState, state_version)` 列表，由应用协调器
//! 在自己的临界区内重建状态。现有 `RecoveryTarget::restore_batch` 只接受
//! 恢复计划，不覆盖这条启动队列路径。

use crate::mock_runtime::application::AppState;
use codeagent_plugin_session_management::storage::{RestoredTurnQueue, SqliteStore, StorageError};
use codeagent_plugin_session_management::turn_storage::{
    restored_turn_state, synchronize_startup_recovery,
};

pub(crate) fn restore_app(store: &SqliteStore) -> Result<AppState, StorageError> {
    synchronize_startup_recovery(store)?;
    app_from_restored_queue(store.queue_limit(), store.restore_turn_queue()?)
}

pub(crate) fn app_from_restored_queue(
    queue_limit: usize,
    (sessions, turns): RestoredTurnQueue,
) -> Result<AppState, StorageError> {
    let mut app =
        AppState::with_queue_limit(queue_limit).map_err(|_| StorageError::InvalidQueueLimit)?;
    for session in sessions {
        app.restore_session(session.into());
    }
    for turn in turns {
        let state = restored_turn_state(&turn.state)?;
        app.restore_turn(
            turn.session_id.into(),
            turn.turn_id.into(),
            state,
            turn.state_version,
        )
        .map_err(|error| StorageError::Recovery(format!("restore application Turn: {error:?}")))?;
    }
    Ok(app)
}
