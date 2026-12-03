//! 二次确认与 Session 删除事务。公开接口仅供核验主体后的应用层使用。

use crate::storage::{
    SqliteStore, StorageError, StorageResult, session_lifecycle::has_unfinished_turn,
};
use rusqlite::{OptionalExtension, Transaction, params};
use sha2::{Digest, Sha256};

mod artifacts;
mod production;
mod purge;
mod view;
pub use artifacts::SessionArtifact;
pub(crate) use artifacts::load_for_export;
pub use production::SqliteSessionDeletionStore;
pub use session_management_contracts::{
    SessionDeletion, SessionDeletionPreview, SessionDeletionReceipt,
};

impl SqliteStore {
    /// 返回应用可以在事务外核验的产物候选；此操作不消耗删除令牌。
    pub fn session_deletion_artifacts(
        &self,
        command: SessionDeletion<'_>,
    ) -> StorageResult<Vec<SessionArtifact>> {
        command_digest(command)?;
        self.with_read_transaction(|tx| {
            require_deletable(tx, command)?;
            artifacts::load(tx, command.session_id)
        })
    }

    /// 应用生成短期随机令牌，SQLite 只保存其 SHA-256 摘要和当时的删除视图。
    pub fn prepare_session_deletion(
        &self,
        command: SessionDeletion<'_>,
        token_digest: &[u8; 32],
    ) -> StorageResult<SessionDeletionPreview> {
        self.prepare_session_deletion_with_artifacts(command, token_digest, &[])
    }

    pub fn prepare_session_deletion_with_artifacts(
        &self,
        command: SessionDeletion<'_>,
        token_digest: &[u8; 32],
        proofs: &[SessionArtifact],
    ) -> StorageResult<SessionDeletionPreview> {
        let command_digest = command_digest(command)?;
        self.with_durable_transaction(|tx| {
            require_deletable(tx, command)?;
            artifacts::verify(tx, command.session_id, proofs)?;
            let view_digest = view::digest(tx, command.session_id)?;
            let now = unix_time(tx)?;
            let expires_at = now.checked_add(60).ok_or_else(conflict)?;
            tx.execute("DELETE FROM session_delete_challenges WHERE expires_at <= ?1", [now])?;
            if tx.execute(
                "INSERT INTO session_delete_challenges(session_id, command_digest, view_digest, token_digest, expires_at)
                 VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT(session_id) DO UPDATE SET view_digest = excluded.view_digest,
                     token_digest = excluded.token_digest, expires_at = excluded.expires_at
                 WHERE session_delete_challenges.command_digest = excluded.command_digest",
                params![command.session_id, command_digest, view_digest, token_digest.as_slice(), expires_at],
            )? != 1 {
                return Err(StorageError::DuplicateIdempotency);
            }
            Ok(SessionDeletionPreview {
                state_version: command.expected_version,
                expires_at_unix_seconds: expires_at,
            })
        })
    }

    /// 整个业务清理、附件队列、审计和回执使用一笔写事务。
    pub fn confirm_session_deletion(
        &self,
        command: SessionDeletion<'_>,
        token_digest: &[u8; 32],
        attachment_eligible_at: &str,
    ) -> StorageResult<SessionDeletionReceipt> {
        self.confirm_session_deletion_with_artifacts(
            command,
            token_digest,
            attachment_eligible_at,
            &[],
        )
    }

    pub fn confirm_session_deletion_with_artifacts(
        &self,
        command: SessionDeletion<'_>,
        token_digest: &[u8; 32],
        attachment_eligible_at: &str,
        proofs: &[SessionArtifact],
    ) -> StorageResult<SessionDeletionReceipt> {
        self.confirm_session_deletion_inner(
            command,
            token_digest,
            attachment_eligible_at,
            proofs,
            None,
        )
    }

    pub fn confirm_session_deletion_with_fence(
        &self,
        command: SessionDeletion<'_>,
        token_digest: &[u8; 32],
        attachment_eligible_at: &str,
        proofs: &[SessionArtifact],
        fence: &crate::storage::SessionDeletionFence,
    ) -> StorageResult<SessionDeletionReceipt> {
        self.confirm_session_deletion_inner(
            command,
            token_digest,
            attachment_eligible_at,
            proofs,
            Some(fence),
        )
    }

    fn confirm_session_deletion_inner(
        &self,
        command: SessionDeletion<'_>,
        token_digest: &[u8; 32],
        attachment_eligible_at: &str,
        proofs: &[SessionArtifact],
        fence: Option<&crate::storage::SessionDeletionFence>,
    ) -> StorageResult<SessionDeletionReceipt> {
        let fingerprint = command_digest(command)?;
        self.with_durable_transaction(|tx| {
            let session_id = command.session_id;
            let replay = tx
                .query_row(
                    "SELECT resulting_version, command_digest = ?2 AND token_digest = ?3
                        AND expires_at > unixepoch('now')
                        AND NOT EXISTS(SELECT 1 FROM sessions WHERE session_id = ?1)
                 FROM session_delete_receipts WHERE session_id = ?1",
                    params![session_id, fingerprint, token_digest.as_slice()],
                    |row| Ok((row.get(0)?, row.get::<_, bool>(1)?)),
                )
                .optional()?;
            if let Some((state_version, matches)) = replay {
                if !matches {
                    return Err(StorageError::NotFound("session".into()));
                }
                // 兼容升级前的有效回执。重放成功之前同样持久化恢复护栏。
                if let Some(fence) = fence {
                    fence.record(session_id)?;
                }
                return Ok(SessionDeletionReceipt {
                    state_version,
                    replayed: true,
                });
            }
            require_deletable(tx, command)?;
            artifacts::verify(tx, session_id, proofs)?;
            let current_view = view::digest(tx, session_id)?;
            let valid: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM session_delete_challenges
                 WHERE session_id = ?1 AND command_digest = ?2 AND view_digest = ?3
                   AND token_digest = ?4 AND expires_at > unixepoch('now'))",
                params![
                    session_id,
                    fingerprint,
                    current_view,
                    token_digest.as_slice()
                ],
                |row| row.get(0),
            )?;
            if !valid {
                return Err(conflict());
            }
            let version = command
                .expected_version
                .checked_add(1)
                .ok_or_else(conflict)?;
            crate::storage::attachment_gc::release_session_references(
                tx,
                session_id,
                attachment_eligible_at,
            )?;
            artifacts::schedule_jobs(tx, proofs, attachment_eligible_at)?;
            tx.execute(
                "DELETE FROM event_backlog WHERE session_id=?1",
                [session_id],
            )?;
            tx.execute("DELETE FROM sse_outbox WHERE session_id=?1", [session_id])?;
            crate::storage::event_delivery::enqueue(
                tx,
                &format!("session:{session_id}:deleted"),
                session_id,
                "session.deleted",
                serde_json::json!({"sessionID":session_id}),
            )?;
            purge::session_data(tx, session_id)?;
            if tx.execute(
                "DELETE FROM sessions WHERE session_id = ?1 AND state_version = ?2",
                params![session_id, command.expected_version],
            )? != 1
            {
                return Err(conflict());
            }
            let now = unix_time(tx)?;
            let expires_at = now.checked_add(90 * 24 * 60 * 60).ok_or_else(conflict)?;
            tx.execute(
                "INSERT INTO session_delete_receipts(session_id, command_digest, token_digest,
                     resulting_version, expires_at) VALUES (?1, ?2, ?3, ?4, ?5)",
                params![
                    session_id,
                    fingerprint,
                    token_digest.as_slice(),
                    version,
                    expires_at
                ],
            )?;
            purge::audit(tx, command, version)?;
            // 主库提交前独立落盘。崩溃时最多保守地排除旧镜像，已返回成功的删除不会复活。
            if let Some(fence) = fence {
                fence.record(session_id)?;
            }
            Ok(SessionDeletionReceipt {
                state_version: version,
                replayed: false,
            })
        })
    }
}

fn command_digest(command: SessionDeletion<'_>) -> StorageResult<String> {
    let parts = [
        command.session_id,
        command.owner_id,
        command.request_id,
        command.idempotency_key,
    ];
    if command.expected_version < 0
        || parts.iter().any(|part| {
            part.trim().is_empty() || part.len() > 256 || part.chars().any(char::is_control)
        })
    {
        return Err(conflict());
    }
    let mut digest = Sha256::new();
    for part in parts {
        digest.update((part.len() as u64).to_be_bytes());
        digest.update(part.as_bytes());
    }
    digest.update(command.expected_version.to_be_bytes());
    Ok(format!("{:x}", digest.finalize()))
}

fn require_deletable(tx: &Transaction<'_>, command: SessionDeletion<'_>) -> StorageResult<()> {
    let session_id = command.session_id;
    let (state, version): (String, i64) = tx
        .query_row(
            "SELECT s.state, s.state_version FROM sessions s JOIN workspaces w USING(workspace_id)
         WHERE s.session_id = ?1 AND w.owner_id = ?2",
            params![session_id, command.owner_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?
        .ok_or_else(|| StorageError::NotFound("session".into()))?;
    if version != command.expected_version
        || !matches!(state.as_str(), "Active" | "Idle" | "Archived")
        || has_unfinished_turn(tx, session_id)?
        || purge::has_unmanaged_data(tx, session_id)?
    {
        return Err(conflict());
    }
    crate::storage::attachment_gc::verify_session_references(tx, session_id)
}

fn unix_time(tx: &Transaction<'_>) -> StorageResult<i64> {
    Ok(tx.query_row("SELECT unixepoch('now')", [], |row| row.get(0))?)
}

fn conflict() -> StorageError {
    StorageError::Conflict("session deletion confirmation, version or contents changed".into())
}
