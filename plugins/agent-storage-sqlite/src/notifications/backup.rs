//! 宿主只记录备份失败的分类。恢复成功后结束同一轮提醒。

use super::{SqliteStore, StorageResult, conflict, fingerprint, publish_committed_notice};
use rusqlite::params;

#[derive(Clone, Copy)]
pub enum BackupNotice {
    Daily,
    Continuous,
}

impl SqliteStore {
    pub fn record_backup_notice(&self, source: BackupNotice, failed: bool) -> StorageResult<()> {
        let source = match source {
            BackupNotice::Daily => "backup.daily",
            BackupNotice::Continuous => "backup.wal",
        };
        self.with_durable_transaction(|tx| {
            if !failed {
                tx.execute(
                    "UPDATE notifications SET state='superseded' WHERE subject_id='local-user'
                        AND category='backup_failure' AND resource_key=?1 AND state IN ('pending','acknowledged')",
                    [source],
                )?;
                return Ok(());
            }
            let ongoing: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM notifications WHERE subject_id='local-user'
                  AND category='backup_failure' AND resource_key=?1 AND state IN ('pending','acknowledged'))",
                [source], |row| row.get(0),
            )?;
            if ongoing {
                return Ok(());
            }
            let (id, timestamp): (String, i64) = tx.query_row(
                "SELECT 'backup-incident:' || lower(hex(randomblob(16))), unixepoch('now')",
                [], |row| Ok((row.get(0)?, row.get(1)?)),
            )?;
            let details = fingerprint(&[source]);
            if tx.execute(
                "INSERT INTO audit_records(audit_id,occurred_at,trace_id,request_id,subject_id,action,resource,
                    decision,details_digest,retention_until)
                 VALUES(?1,strftime('%Y-%m-%dT%H:%M:%fZ','now'),?1,?1,'local-user','backup.failed',?2,
                    'failed',?3,strftime('%Y-%m-%dT%H:%M:%fZ','now','+90 days'))",
                params![id,source,details],
            )? != 1 {
                return Err(conflict());
            }
            publish_committed_notice(tx, &id, "local-user", "backup_failure", source, timestamp)
        })
    }
}
