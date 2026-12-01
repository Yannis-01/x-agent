//! 手动全量备份的确认审计和持久重试判定。

use crate::storage::{SqliteStore, StorageError, StorageResult};
use rusqlite::{OptionalExtension, params};

impl SqliteStore {
    /// 每个备份 ID 只对应一份已确认命令。确认令牌以摘要持久化。
    pub fn record_manual_backup_confirmation(
        &self,
        backup_id: &str,
        request_id: &str,
        token_digest: &str,
        allow_new: impl FnOnce() -> bool,
    ) -> StorageResult<bool> {
        self.with_transaction(|transaction| {
            let existing = transaction.query_row(
                "SELECT request_id, details_digest, retention_until > strftime('%Y-%m-%dT%H:%M:%fZ', 'now')
                 FROM audit_records WHERE audit_id = ?1 AND action = 'backup.create'
                   AND resource = ?1 AND subject_id = 'local-user' AND decision = 'confirmed'",
                [backup_id],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?, row.get::<_, bool>(2)?)),
            ).optional()?;
            if let Some((stored_request, stored_digest, valid)) = existing {
                return if valid && stored_request == request_id && stored_digest == token_digest {
                    Ok(true)
                } else {
                    Err(StorageError::Conflict("backup idempotency key conflicts".into()))
                };
            }
            // 获取数据库写连接后再检查短期授权。持久回执仍可独立重试。
            if !allow_new() {
                return Ok(false);
            }
            transaction.execute(
                "INSERT INTO audit_records(audit_id, occurred_at, trace_id, request_id,
                   subject_id, action, resource, decision, details_digest, retention_until)
                 VALUES (?1, strftime('%Y-%m-%dT%H:%M:%fZ', 'now'), ?2, ?2, 'local-user',
                   'backup.create', ?1, 'confirmed', ?3, strftime('%Y-%m-%dT%H:%M:%fZ', 'now', '+90 days'))",
                params![backup_id, request_id, token_digest],
            )?;
            Ok(true)
        })
    }

    pub fn has_manual_backup_publication(&self, backup_id: &str) -> StorageResult<bool> {
        self.with_read_connection(|connection| {
            Ok(connection.query_row(
                "SELECT EXISTS(SELECT 1 FROM audit_records
                 WHERE audit_id = ?1 AND resource = ?2 AND action = 'backup.publish')",
                params![publication_id(backup_id), backup_id],
                |row| row.get(0),
            )?)
        })
    }

    /// 发布后追加独立审计事实，用镜像摘要绑定不可变回执。
    pub fn record_manual_backup_publication(
        &self,
        backup_id: &str,
        image_digest: &str,
    ) -> StorageResult<bool> {
        self.with_transaction(|transaction| {
            let outcome_id = publication_id(backup_id);
            let inserted = transaction.execute(
                "INSERT INTO audit_records(audit_id, occurred_at, trace_id, request_id,
                   subject_id, action, resource, decision, details_digest, retention_until)
                 SELECT ?2, strftime('%Y-%m-%dT%H:%M:%fZ', 'now'), trace_id, request_id,
                   subject_id, 'backup.publish', resource, 'completed', ?3, retention_until
                 FROM audit_records WHERE audit_id = ?1 AND resource = ?1
                   AND action = 'backup.create' AND decision = 'confirmed'
                 ON CONFLICT(audit_id) DO NOTHING",
                params![backup_id, outcome_id, image_digest],
            )?;
            if inserted == 1 {
                return Ok(true);
            }
            let same_image: bool = transaction.query_row(
                "SELECT EXISTS(SELECT 1 FROM audit_records WHERE audit_id = ?1
                   AND resource = ?2 AND action = 'backup.publish' AND details_digest = ?3)",
                params![outcome_id, backup_id, image_digest],
                |row| row.get(0),
            )?;
            if same_image {
                Ok(false)
            } else {
                Err(StorageError::Conflict(
                    "backup publication receipt conflicts".into(),
                ))
            }
        })
    }
}

fn publication_id(backup_id: &str) -> String {
    format!("{backup_id}:published")
}

#[cfg(test)]
#[path = "../../../tests/unit/storage/backup/manual_audit/tests.rs"]
mod tests;
