//! 原子校验 Session 分支命令并保存分支及其领域事实。

use crate::storage::{SqliteStore, StorageError, StorageResult};
use context_management_contracts::{BranchCreateError, SessionBranchCommand, SessionBranchWriter};
use rusqlite::{OptionalExtension, params};
use sha2::{Digest, Sha256};

impl SqliteStore {
    /// 供本机可信调用者使用的兼容入口。设备命令通过带主体的存储端口。
    pub fn create_branch_checked(
        &self,
        branch_id: &str,
        session_id: &str,
        parent_branch_id: Option<&str>,
        fork_event_id: Option<&str>,
    ) -> StorageResult<()> {
        self.create_branch_in_session(SessionBranchCommand {
            session_id,
            owner_id: None,
            branch_id,
            parent_branch_id,
            fork_event_id,
        })
    }

    fn create_branch_in_session(&self, command: SessionBranchCommand<'_>) -> StorageResult<()> {
        let SessionBranchCommand {
            session_id,
            owner_id,
            branch_id,
            parent_branch_id,
            fork_event_id,
        } = command;
        // 主体核验和幂等判断都在写锁内，设备无法通过回执判断其他主体的分支。
        self.with_immediate_write_transaction(|transaction| {
            let session_visible: bool = transaction.query_row(
                "SELECT EXISTS(
                    SELECT 1 FROM sessions s JOIN workspaces w USING(workspace_id)
                    WHERE s.session_id = ?1 AND (?2 IS NULL OR w.owner_id = ?2)
                 )",
                params![session_id, owner_id],
                |row| row.get(0),
            )?;
            if !session_visible {
                return Err(StorageError::NotFound("session".into()));
            }
            let parent_config: Option<(String, String)> = parent_branch_id.map(|parent| {
                transaction.query_row(
                    "SELECT config_snapshot_id, plugin_versions_json
                     FROM session_branches WHERE branch_id = ?1 AND session_id = ?2",
                    params![parent, session_id], |row| Ok((row.get(0)?, row.get(1)?)),
                ).optional()?.ok_or_else(|| StorageError::NotFound("parent branch".into()))
            }).transpose()?;
            let fork_event_id = fork_event_id.unwrap_or("genesis");
            if let Some((existing_session, existing_parent, existing_fork)) = transaction
                .query_row(
                    "SELECT session_id, parent_branch_id, fork_event_id
                     FROM session_branches WHERE branch_id = ?1",
                    [branch_id],
                    |row| Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, Option<String>>(1)?,
                        row.get::<_, String>(2)?,
                    )),
                )
                .optional()?
            {
                if existing_session == session_id
                    && existing_parent.as_deref() == parent_branch_id
                    && existing_fork == fork_event_id
                {
                    return Ok(());
                }
                return Err(StorageError::Conflict("branch identity is already used".into()));
            }
            crate::storage::session_lifecycle::require_open_session(transaction, session_id)?;
            crate::storage::branch_fork::verify_cut(transaction, session_id, parent_branch_id, fork_event_id)?;
            let (config, plugins) = parent_config.as_ref().map_or(
                ("config-default", "{}"), |(config, versions)| (config.as_str(), versions.as_str())
            );
            transaction.execute(
                "INSERT INTO session_branches(branch_id, session_id, parent_branch_id, fork_event_id,
                 config_snapshot_id, plugin_versions_json, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, CURRENT_TIMESTAMP)",
                params![branch_id, session_id, parent_branch_id, fork_event_id, config, plugins],
            )?;
            let payload = serde_json::json!({
                "branch_id": branch_id,
                "parent_branch_id": parent_branch_id,
                "fork_event_id": fork_event_id,
            }).to_string();
            let occurred_at: String = transaction.query_row(
                "SELECT strftime('%Y-%m-%dT%H:%M:%fZ', 'now')", [], |row| row.get(0),
            )?;
            crate::storage::events::append_event_to(
                transaction,
                &format!("branch:{branch_id}:created"),
                session_id,
                None,
                "BranchCreated",
                1,
                Some(&payload),
                &format!("{:x}", Sha256::digest(payload.as_bytes())),
                None,
                &occurred_at,
            )?;
            Ok(())
        })
    }
}

impl SessionBranchWriter for SqliteStore {
    fn create_checked_branch(
        &self,
        command: SessionBranchCommand<'_>,
    ) -> Result<(), BranchCreateError> {
        self.create_branch_in_session(command)
            .map_err(|error| match error {
                StorageError::NotFound(_) => BranchCreateError::NotFound,
                StorageError::Conflict(_) | StorageError::TurnConflict => {
                    BranchCreateError::Conflict
                }
                StorageError::WriteContention => BranchCreateError::Busy,
                StorageError::SessionRecoveryRequired => BranchCreateError::RecoveryRequired,
                _ => BranchCreateError::Unavailable,
            })
    }
}
