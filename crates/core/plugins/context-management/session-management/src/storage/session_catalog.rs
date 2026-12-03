//! 本机会话列表由工作区归属限定，使用稳定标识分页。

use crate::storage::{SqliteStore, StorageResult};
pub use context_management_contracts::SessionCatalogEntry;
use context_management_contracts::{SessionCatalogError, SessionCatalogReader};
use rusqlite::params;

impl SessionCatalogReader for SqliteStore {
    fn read_session_catalog(
        &self,
        owner: &str,
        after: Option<&str>,
        limit: u32,
    ) -> Result<Vec<SessionCatalogEntry>, SessionCatalogError> {
        self.session_catalog(owner, after, limit)
            .map_err(|_| SessionCatalogError)
    }
}

impl SqliteStore {
    pub fn session_catalog(
        &self,
        owner: &str,
        after: Option<&str>,
        limit: u32,
    ) -> StorageResult<Vec<SessionCatalogEntry>> {
        self.with_read_connection(|db| {
            // 根据主键推进分页。标题只来自同主体会话的创建回执，历史会话可没有标题。
            let mut query = db.prepare_cached(
                "SELECT s.session_id, s.workspace_id,
                        (SELECT r.title FROM session_create_receipts r
                          WHERE r.owner_id = w.owner_id AND r.workspace_id = s.workspace_id
                            AND r.session_id = s.session_id ORDER BY r.idempotency_key LIMIT 1),
                        s.state, s.state_version, s.updated_at,
                        CASE WHEN typeof(s.retention_until) = 'text' THEN s.retention_until END
                 FROM sessions s JOIN workspaces w ON w.workspace_id = s.workspace_id
                 WHERE w.owner_id = ?1 AND s.session_id > ?2 COLLATE BINARY
                   AND s.state IN ('Active', 'Idle', 'Archived', 'RecoveryError', 'Recovering')
                 ORDER BY s.session_id COLLATE BINARY LIMIT ?3",
            )?;
            Ok(query
                .query_map(params![owner, after.unwrap_or_default(), limit], |row| {
                    Ok(SessionCatalogEntry {
                        session_id: row.get(0)?,
                        workspace_id: row.get(1)?,
                        title: row.get(2)?,
                        state: row.get(3)?,
                        state_version: row.get(4)?,
                        updated_at: row.get(5)?,
                        retention_until: row.get(6)?,
                    })
                })?
                .collect::<Result<_, _>>()?)
        })
    }
}
