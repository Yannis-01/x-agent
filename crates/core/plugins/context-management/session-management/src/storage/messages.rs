//! 按已提交的完成事实读取助手正文。

use crate::storage::{SqliteStore, StorageError, StorageResult};
use context_management_contracts::{SessionMessageQuery, SessionMessageReader};
use rusqlite::{OptionalExtension, params};
use std::io;

pub use context_management_contracts::CompletedSessionMessage as CompletedOutput;

impl SqliteStore {
    /// 消息、Turn、分支及其完成事实必须绑定同一会话。
    pub fn load_completed_output(
        &self,
        session_id: &str,
        message_id: &str,
    ) -> StorageResult<Option<CompletedOutput>> {
        self.read_completed_output(SessionMessageQuery {
            session_id,
            message_id,
            owner_id: None,
        })
    }

    fn read_completed_output(
        &self,
        query: SessionMessageQuery<'_>,
    ) -> StorageResult<Option<CompletedOutput>> {
        let raw: Option<(String, String)> = self.with_read_connection(|connection| {
            Ok(connection
                .query_row(
                    "SELECT t.turn_id, m.content_json
                     FROM messages m
                     JOIN turns t ON t.turn_id = m.turn_id
                        AND t.session_id = m.session_id AND t.branch_id = m.branch_id
                     JOIN session_branches b ON b.branch_id = m.branch_id
                        AND b.session_id = m.session_id
                     JOIN sessions s ON s.session_id = m.session_id
                     JOIN workspaces w ON w.workspace_id = s.workspace_id
                     JOIN events e ON e.event_id = t.turn_id || ':state:' || t.state_version
                        AND e.session_id = t.session_id AND e.turn_id = t.turn_id
                     WHERE m.session_id = ?1 AND m.message_id = ?2
                        AND (?3 IS NULL OR w.owner_id = ?3)
                        AND m.role = 'assistant' AND m.content_json IS NOT NULL
                        AND t.state = 'Completed' AND e.event_type = 'TurnCompleted'
                        AND e.event_version = 1
                        AND CASE WHEN json_valid(e.payload_json)
                            THEN json_extract(e.payload_json, '$.output_message_id')
                            END = m.message_id",
                    params![query.session_id, query.message_id, query.owner_id],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .optional()?)
        })?;
        raw.map(|(turn_id, content)| {
            let text = serde_json::from_str(&content)
                .map_err(|_| StorageError::Recovery("invalid completed output text".into()))?;
            Ok(CompletedOutput { turn_id, text })
        })
        .transpose()
    }
}

impl SessionMessageReader for SqliteStore {
    fn completed_message(
        &self,
        query: SessionMessageQuery<'_>,
    ) -> io::Result<Option<CompletedOutput>> {
        self.read_completed_output(query).map_err(io::Error::other)
    }
}
