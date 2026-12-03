//! 导出预览与发布事务。发布前复核授权、版本和投影摘要。

use super::{conflict, snapshot};
use crate::storage::{SqliteStore, StorageError, StorageResult};
use context_management_contracts::{
    SessionExportAudit, SessionExportError, SessionExportQuery, SessionExportReceipt,
    SessionExportSnapshot, SessionExportStore,
};
use rusqlite::{Connection, params};
use sha2::{Digest, Sha256};

impl SessionExportStore for SqliteStore {
    fn begin_export(
        &self,
        query: SessionExportQuery<'_>,
        key_digest: &str,
    ) -> Result<[u8; 32], SessionExportError> {
        self.with_read_transaction(|tx| {
            let view = snapshot(tx, query.session, query.owner, query.version, query.maximum)?;
            if has_export(tx, key_digest)? {
                return Err(StorageError::DuplicateIdempotency);
            }
            Ok(view.digest)
        })
        .map_err(export_error)
    }

    fn read_export(
        &self,
        query: SessionExportQuery<'_>,
    ) -> Result<SessionExportSnapshot, SessionExportError> {
        self.session_export_snapshot(query.session, query.owner, query.version, query.maximum)
            .map_err(export_error)
    }

    fn commit_export(
        &self,
        audit: SessionExportAudit<'_>,
    ) -> Result<SessionExportReceipt, SessionExportError> {
        self.commit_export_receipt(audit).map_err(export_error)
    }

    fn authorize_export(&self, session: &str, owner: &str) -> Result<(), SessionExportError> {
        match self.owns_session(owner, session) {
            Ok(true) => Ok(()),
            Ok(false) => Err(SessionExportError::NotFound),
            Err(error) => Err(export_error(error)),
        }
    }
}

impl SqliteStore {
    /// 已提交的导出键在审计保留期内不再分配新令牌。
    pub fn has_session_export(&self, key_digest: &str) -> StorageResult<bool> {
        self.with_read_connection(|connection| has_export(connection, key_digest))
    }

    pub fn session_export_snapshot(
        &self,
        session: &str,
        owner: &str,
        version: i64,
        maximum: usize,
    ) -> StorageResult<SessionExportSnapshot> {
        self.with_read_transaction(|tx| snapshot(tx, session, owner, version, maximum))
    }

    pub fn record_session_export(&self, audit: SessionExportAudit<'_>) -> StorageResult<()> {
        self.commit_export_receipt(audit).map(|_| ())
    }

    fn commit_export_receipt(
        &self,
        audit: SessionExportAudit<'_>,
    ) -> StorageResult<SessionExportReceipt> {
        // 先取得写锁，在同一事务内完成权威读取、摘要复验和审计插入。
        self.with_durable_immediate_write_transaction(|tx| {
            let view = snapshot(tx, audit.session, audit.owner, audit.version, audit.maximum)?;
            if view.digest != *audit.view_digest {
                return Err(conflict());
            }
            let audit_id = format!("session-export:{}", audit.key_digest);
            let resource = format!("{:x}", Sha256::digest(view.session.as_bytes()));
            // 幂等键和命令仅保存摘要。重启后过期的句柄不能绕过确认重新签发。
            if tx.execute(
                "INSERT INTO audit_records(audit_id, occurred_at, trace_id, request_id, subject_id,
                    action, resource, decision, details_digest, retention_until)
                 VALUES (?1, strftime('%Y-%m-%dT%H:%M:%fZ','now'), ?2, ?3, ?4,
                    'session.export', ?5, 'exported', ?6, strftime('%Y-%m-%dT%H:%M:%fZ','now','+90 days'))
                 ON CONFLICT(audit_id) DO NOTHING",
                params![audit_id, audit.command_digest, audit.command_digest, view.owner, resource, audit.zip_digest],
            )? != 1 {
                return Err(StorageError::DuplicateIdempotency);
            }
            Ok(SessionExportReceipt {
                session: view.session,
                owner: view.owner,
                key_digest: audit.key_digest.into(),
                zip_digest: audit.zip_digest.into(),
            })
        })
    }
}

fn has_export(connection: &Connection, key_digest: &str) -> StorageResult<bool> {
    Ok(connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM audit_records WHERE audit_id=?1 AND action='session.export')",
        [format!("session-export:{key_digest}")],
        |row| row.get(0),
    )?)
}

fn export_error(error: StorageError) -> SessionExportError {
    match error {
        StorageError::NotFound(_) => SessionExportError::NotFound,
        StorageError::Conflict(_) | StorageError::DuplicateIdempotency => {
            SessionExportError::Conflict
        }
        _ => SessionExportError::Unavailable,
    }
}
