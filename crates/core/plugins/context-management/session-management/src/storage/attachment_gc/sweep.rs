//! 有界批次及管理目录文件执行器的调用边界。

use super::{SqliteStore, StorageResult, require_claim, require_retry_time};

const MAX_BATCH: usize = 32;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AttachmentCleanupOutcome {
    /// 管理目录文件已经删除，或幂等确认目标文件已不存在。
    Removed,
    Retry,
}

#[derive(Debug, Default, Eq, PartialEq)]
pub struct AttachmentGcSweepReport {
    pub removed: usize,
    pub deferred: usize,
}

impl SqliteStore {
    /// 当前批次及重试时间共用同一次 SQLite UTC 取时。
    pub fn attachment_gc_window(&self) -> StorageResult<(String, String)> {
        self.with_read_connection(|connection| {
            Ok(connection.query_row(
                "SELECT strftime('%Y-%m-%dT%H:%M:%fZ', 'now'),
                        strftime('%Y-%m-%dT%H:%M:%fZ', 'now', '+5 minutes')",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?)
        })
    }

    /// 执行一次有界批次。受信任的文件处理器使用已绑定的管理目录及只读回收文件名。
    /// 处理器必须支持中断后的幂等重试，调度器在处理器返回前保持实例锁。
    pub fn sweep_attachment_gc(
        &self,
        now: &str,
        retry_at: &str,
        mut cancelled: impl FnMut() -> bool,
        mut cleanup: impl FnMut(&str) -> AttachmentCleanupOutcome,
    ) -> StorageResult<AttachmentGcSweepReport> {
        self.with_read_connection(|connection| require_retry_time(connection, now, retry_at))?;
        let mut report = AttachmentGcSweepReport::default();
        for _ in 0..MAX_BATCH {
            if cancelled() {
                break;
            }
            let Some(claim) = self.claim_attachment_gc(now)? else {
                break;
            };
            if cancelled() {
                self.with_transaction(|transaction| {
                    require_claim(transaction, &claim)?;
                    transaction.execute(
                        "UPDATE attachment_gc_jobs SET state = 'Pending' WHERE job_id = ?1",
                        [&claim.job_id],
                    )?;
                    Ok(())
                })?;
                break;
            }
            // SQLite 事务先交付认领。文件等待期间允许其他领域事务继续提交。
            match cleanup(claim.file_name()) {
                AttachmentCleanupOutcome::Removed => {
                    self.finish_attachment_gc(&claim, now)?;
                    report.removed += 1;
                }
                AttachmentCleanupOutcome::Retry => {
                    self.defer_attachment_gc(&claim, now, retry_at)?;
                    report.deferred += 1;
                }
            }
        }
        Ok(report)
    }
}
