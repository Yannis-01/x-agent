//! 从离线安装证明投影审计。持久收据与审计同事务提交。

use crate::storage::{SqliteStore, StorageError, StorageResult, attachment_gc::is_file_digest};
use rusqlite::{OptionalExtension, params};

pub struct PluginInstallationAudit<'a> {
    pub plugin_id: &'a str,
    pub version: &'a str,
    pub package_sha256: &'a str,
    pub receipt_sha256: &'a str,
}

impl SqliteStore {
    /// 调用方已按有效信任根核验包，或持有历史永久撤销证明中的安装收据。
    pub fn project_plugin_installation(
        &self,
        record: PluginInstallationAudit<'_>,
    ) -> StorageResult<bool> {
        if !is_file_digest(record.package_sha256)
            || !is_file_digest(record.receipt_sha256)
            || [record.plugin_id, record.version].iter().any(|value| {
                value.is_empty() || value.trim() != *value || value.chars().any(char::is_control)
            })
        {
            return Err(conflict());
        }
        self.with_durable_immediate_write_transaction(|tx| {
            let previous = tx.query_row(
                "SELECT package_sha256,receipt_sha256 FROM plugin_install_audit_receipts
                 WHERE plugin_id=?1 AND plugin_version=?2",
                params![record.plugin_id, record.version],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
            ).optional()?;
            if let Some((package, receipt)) = previous {
                // 即使业务审计已按期清理，也不重复记录同一次安装。
                return if package == record.package_sha256 && receipt == record.receipt_sha256 {
                    Ok(false)
                } else {
                    Err(conflict())
                };
            }
            tx.execute(
                "INSERT INTO plugin_install_audit_receipts
                 (plugin_id,plugin_version,package_sha256,receipt_sha256) VALUES(?1,?2,?3,?4)",
                params![record.plugin_id, record.version, record.package_sha256, record.receipt_sha256],
            )?;
            let audit_id = format!("plugin-install:{}", record.package_sha256);
            // 原始磁盘收据没有时间字段。此时刻表示主库首次确认安装证明。
            tx.execute(
                "INSERT INTO audit_records(audit_id,occurred_at,trace_id,request_id,subject_id,
                     plugin_id,plugin_version,action,resource,decision,details_digest,retention_until)
                 VALUES(?1,strftime('%Y-%m-%dT%H:%M:%fZ','now'),?1,?1,'local-launcher',
                     ?2,?3,'plugin.install',?4,'installed',?5,strftime('%Y-%m-%dT%H:%M:%fZ','now','+90 days'))",
                params![audit_id, record.plugin_id, record.version, record.package_sha256, record.receipt_sha256],
            )?;
            Ok(true)
        })
    }
}

fn conflict() -> StorageError {
    StorageError::Conflict("plugin installation audit evidence conflicts".into())
}
