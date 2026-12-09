//! SQLite 自身写事务的提交事实，不用于 SSE 的范围判断或状态快照。

use super::StorageResult;
use rusqlite::{OptionalExtension, params};
use serde_json::Value;

fn directory_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<String> {
    row.get(0)
}

/// 事务内捕获会话目录；会话行不存在返回 `None`。
///
/// 删除类事务在 DELETE 前经过本函数，捕获仍然成立。
pub(crate) fn capture_directory(
    transaction: &rusqlite::Transaction<'_>,
    session: &str,
) -> StorageResult<Option<String>> {
    let directory = transaction
        .query_row(
            "SELECT w.root_path FROM sessions s JOIN workspaces w USING(workspace_id)
             WHERE s.session_id=?1",
            params![session],
            directory_row,
        )
        .optional()?;
    Ok(directory)
}

/// 事务内捕获路由并记入待发事实（直接事实点：不经 events 表追加的场景）。
/// 会话行不存在时静默丢弃（与既有发件箱行为一致）。
pub(crate) fn stage_fact(
    transaction: &rusqlite::Transaction<'_>,
    session_id: &str,
    fact: &str,
    payload: Value,
) -> StorageResult<()> {
    if let Some(directory) = capture_directory(transaction, session_id)? {
        crate::storage::events::stage_session_fact(core_contracts::sse_event::SessionFact {
            session_id: session_id.to_owned(),
            turn_id: None,
            parent_session_id: None,
            directory: Some(directory),
            fact: fact.to_owned(),
            payload,
        });
    }
    Ok(())
}
