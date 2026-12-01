//! 诊断导出只读取迁移元数据，并以持久审计记录确认命令的幂等边界。

use crate::storage::{SqliteStore, StorageError, StorageResult};
use rusqlite::params;

impl SqliteStore {
    pub fn diagnostic_storage_versions(&self) -> StorageResult<(u64, u64)> {
        self.with_read_connection(|connection| {
            Ok(connection.query_row(
                "SELECT (SELECT schema_version FROM pragma_schema_version), COALESCE(MAX(version), 0)
                 FROM _sqlx_migrations WHERE success = 1",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?)
        })
    }

    pub fn has_diagnostic_export(&self, key_digest: &[u8; 32]) -> StorageResult<bool> {
        self.with_read_connection(|connection| {
            Ok(connection.query_row(
                "SELECT EXISTS(SELECT 1 FROM audit_records WHERE audit_id=?1 AND action='diagnostics.export')",
                [audit_id(key_digest)],
                |row| row.get(0),
            )?)
        })
    }

    pub fn record_diagnostic_export(
        &self,
        key_digest: &[u8; 32],
        command_digest: &[u8; 32],
        archive_digest: &[u8; 32],
        device_digest: Option<&[u8; 32]>,
        confirmation_valid: impl FnOnce() -> bool,
    ) -> StorageResult<()> {
        self.with_durable_transaction(|tx| {
            // 写锁等待期间令牌也可能到期。审计不保存调用方提供的原始标识。
            if !confirmation_valid() {
                return Err(StorageError::Conflict(
                    "diagnostic confirmation expired".into(),
                ));
            }
            let command = hex(command_digest);
            let rows = tx.execute(
                "INSERT INTO audit_records(audit_id, occurred_at, trace_id, request_id, subject_id, device_id,
                  action, resource, decision, details_digest, retention_until)
                 VALUES (?1, strftime('%Y-%m-%dT%H:%M:%fZ','now'), ?2, ?2, 'local-user', ?4,
                  'diagnostics.export', 'local-diagnostics', 'exported', ?3,
                  strftime('%Y-%m-%dT%H:%M:%fZ','now','+90 days'))
                 ON CONFLICT(audit_id) DO NOTHING",
                params![audit_id(key_digest), command, hex(archive_digest), device_digest.map(hex)],
            )?;
            if rows != 1 {
                return Err(StorageError::DuplicateIdempotency);
            }
            Ok(())
        })
    }
}

fn audit_id(digest: &[u8; 32]) -> String {
    format!("diagnostics-export:{}", hex(digest))
}

fn hex(digest: &[u8; 32]) -> String {
    format!("{:x}", sha2::digest::Output::<sha2::Sha256>::from(*digest))
}
