//! 在进程独占锁下恢复未完成的附件回收认领。

use super::{SAFE_ATTACHMENT, SqliteStore, StorageResult};

/// 日志 target。
const LOG_TARGET: &str = "codeagent_storage";

#[derive(Debug, Default, Eq, PartialEq)]
pub struct AttachmentGcRecoveryReport {
    pub requeued: usize,
    pub inconsistent: usize,
}

impl SqliteStore {
    /// 调用方持有数据目录实例锁，且当前进程无正在运行的回收批次。
    pub fn recover_attachment_gc_claims(&self) -> StorageResult<AttachmentGcRecoveryReport> {
        let report = self.with_transaction(|transaction| {
            let interrupted: usize = transaction.query_row(
                "SELECT COUNT(*) FROM attachment_gc_jobs WHERE state = 'Claimed'",
                [],
                |row| row.get(0),
            )?;
            if interrupted == 0 {
                return Ok(AttachmentGcRecoveryReport::default());
            }
            // 只重置队列状态。附件继续保持 Deleting，保护可能已移走的物理文件。
            let requeued = transaction.execute(
                &format!(
                    "UPDATE attachment_gc_jobs AS j
                     SET state = 'Pending', last_error = 'worker_interrupted'
                     WHERE j.state = 'Claimed' AND j.attempts BETWEEN 1 AND 9223372036854775806
                       AND julianday(j.eligible_at) IS NOT NULL
                       AND (SELECT COUNT(*) FROM attachment_gc_jobs other
                            WHERE other.attachment_id = j.attachment_id
                              AND other.state = 'Claimed') = 1
                       AND EXISTS (
                           SELECT 1 FROM attachments a WHERE a.attachment_id = j.attachment_id
                             AND a.state = 'Deleting' AND julianday(a.delete_after) IS NOT NULL
                             AND {SAFE_ATTACHMENT}
                       )"
                ),
                [],
            )?;
            Ok(AttachmentGcRecoveryReport {
                requeued,
                inconsistent: interrupted - requeued,
            })
        })?;
        if report.inconsistent > 0 {
            // 事务已结束，只记录已算出的标量。
            agent_telemetry::event!(Warn, "attachment_gc_claims_could_not_be_requeued");
            tracing::warn!(
                target: LOG_TARGET,
                attachment_gc_interrupted = report.requeued + report.inconsistent,
                attachment_gc_requeued = report.requeued,
                "attachment_gc_claims_could_not_be_requeued"
            );
        }
        Ok(report)
    }
}
