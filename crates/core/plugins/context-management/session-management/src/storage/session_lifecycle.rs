//! 手动归档与恢复的持久状态和幂等事实。

use crate::storage::{SqliteStore, StorageError, StorageResult, events::append_event_to};
use rusqlite::{OptionalExtension, Transaction, params};
use sha2::{Digest, Sha256};

use core_contracts::{
    SessionChange, SessionCommand, SessionLifecycleError, SessionLifecycleStore, SessionTransition,
};

impl SessionLifecycleStore for SqliteStore {
    fn change(
        &self,
        command: SessionCommand<'_>,
    ) -> Result<SessionTransition, SessionLifecycleError> {
        self.change_session(command).map_err(|error| match error {
            StorageError::NotFound(_) => SessionLifecycleError::NotFound,
            StorageError::Conflict(_) | StorageError::DuplicateIdempotency => {
                SessionLifecycleError::Conflict
            }
            StorageError::WriteContention => SessionLifecycleError::Busy,
            _ => SessionLifecycleError::Unavailable,
        })
    }
}

impl SqliteStore {
    /// 用同一事务验证主体、版本和空闲条件，并提交状态与可重放回执。
    pub fn change_session(&self, command: SessionCommand<'_>) -> StorageResult<SessionTransition> {
        if command.request_id.trim().is_empty()
            || command.idempotency_key.trim().is_empty()
            || command.expected_version < 0
        {
            return Err(conflict());
        }
        // 在查会话版本和原回执前申请写锁，触发统一的有限等待。
        self.with_immediate_write_transaction(|transaction| {
            let session = command.session_id;
            let (state, version): (String, i64) = transaction.query_row(
                "SELECT s.state, s.state_version FROM sessions s JOIN workspaces w USING(workspace_id)
                 WHERE s.session_id = ?1 AND (?2 IS NULL OR w.owner_id = ?2)",
                params![session, command.owner_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            ).optional()?.ok_or_else(|| StorageError::NotFound("session".into()))?;
            let (target, fact) = match command.change {
                SessionChange::Archive => ("Archived", "SessionArchived"),
                SessionChange::Restore => ("Active", "SessionRestored"),
            };
            let version_after = command.expected_version.checked_add(1).ok_or_else(conflict)?;
            let event_id = format!("session-command:{}", hash_parts(&[session, command.idempotency_key]));
            let version_text = command.expected_version.to_string();
            let fingerprint = hash_parts(&[fact, command.request_id, &version_text]);
            // 归档和恢复共用幂等键空间。重试返回原事件版本，当前会话状态可以已经推进。
            if let Some(matches) = transaction.query_row(
                "SELECT event_type = ?3 AND json_extract(payload_json, '$.request_fingerprint') IS ?4
                 FROM events WHERE event_id = ?1 AND session_id = ?2",
                params![event_id, session, fact, fingerprint],
                |row| row.get::<_, bool>(0),
            ).optional()? {
                return matches
                    .then_some(SessionTransition { state: target, state_version: version_after, committed_at: None })
                    .ok_or(StorageError::DuplicateIdempotency);
            }
            if version != command.expected_version {
                return Err(conflict());
            }
            match command.change {
                SessionChange::Archive => {
                    if !matches!(state.as_str(), "Active" | "Idle") || has_unfinished_turn(transaction, session)? {
                        return Err(conflict());
                    }
                }
                SessionChange::Restore if state != "Archived" => return Err(conflict()),
                SessionChange::Restore => {}
            }
            let now: String = transaction.query_row(
                "SELECT strftime('%Y-%m-%dT%H:%M:%fZ', 'now')", [], |row| row.get(0),
            )?;
            let changed = transaction.execute(
                "UPDATE sessions SET state = ?3, state_version = ?4, updated_at = ?5,
                    archived_at = CASE WHEN ?3 = 'Archived' THEN ?5 ELSE NULL END
                 WHERE session_id = ?1 AND state_version = ?2",
                params![session, version, target, version_after, now],
            )?;
            if changed != 1 {
                return Err(conflict());
            }
            let payload = serde_json::json!({
                "state": target, "state_version": version_after, "request_fingerprint": fingerprint,
            }).to_string();
            append_event_to(
                transaction, &event_id, session, None, fact, 1, Some(&payload),
                &format!("{:x}", Sha256::digest(payload.as_bytes())), None, &now,
            )?;
            Ok(SessionTransition { state: target, state_version: version_after, committed_at: Some(now) })
        })
    }
}

/// 接纳和执行槽恢复在各自的写事务中再次校验 Session 状态。
pub(super) fn require_open_session(
    transaction: &Transaction<'_>,
    session_id: &str,
) -> StorageResult<()> {
    let state = transaction
        .query_row(
            "SELECT state FROM sessions WHERE session_id = ?1",
            [session_id],
            |row| row.get::<_, String>(0),
        )
        .optional()?;
    match state.as_deref() {
        Some("Active" | "Idle") => Ok(()),
        Some("RecoveryError" | "Recovering") => Err(StorageError::SessionRecoveryRequired),
        Some(_) => Err(StorageError::TurnConflict),
        None => Err(StorageError::NotFound("session".into())),
    }
}

pub(super) fn has_unfinished_turn(
    transaction: &Transaction<'_>,
    session_id: &str,
) -> StorageResult<bool> {
    Ok(transaction.query_row(
        "SELECT EXISTS(
            SELECT 1 FROM turns WHERE session_id = ?1
              AND state NOT IN ('Completed', 'Cancelled', 'Failed')
            UNION ALL
            SELECT 1 FROM queue_entries WHERE session_id = ?1
              AND state IN ('Queued', 'Admitted', 'Running')
         )",
        [session_id],
        |row| row.get(0),
    )?)
}

fn conflict() -> StorageError {
    StorageError::Conflict("session version, lifecycle or execution state changed".into())
}

fn hash_parts(parts: &[&str]) -> String {
    let mut digest = Sha256::new();
    for part in parts {
        digest.update((part.len() as u64).to_be_bytes());
        digest.update(part.as_bytes());
    }
    format!("{:x}", digest.finalize())
}
