//! 附件回收任务的认领、重试和持久完成。

use crate::storage::{SqliteStore, StorageError, StorageResult};
use rusqlite::{Connection, OptionalExtension, params};
use sha2::{Digest, Sha256};
use std::sync::{Arc, Mutex, Weak};

mod recovery;
mod references;
mod session_artifact_gc;
mod sweep;
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod unix_files;
#[cfg(windows)]
mod windows_files;
pub use recovery::AttachmentGcRecoveryReport;
pub(crate) use references::{release_session_references, verify_session_references};
pub use sweep::{AttachmentCleanupOutcome, AttachmentGcSweepReport};
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub use unix_files::UnixAttachmentFiles;
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub use unix_files::{ArtifactDirectory, create_private_managed_directory};
#[cfg(windows)]
pub use windows_files::WindowsAttachmentFiles;
#[cfg(windows)]
pub use windows_files::{ArtifactDirectory, create_private_managed_directory};

pub use tool_execution_contracts::artifact::ArtifactPublicationError;

/// 日志 target。
const LOG_TARGET: &str = "codeagent_storage";

// 常规认领、恢复和完成共用真实引用与路径边界。历史引用可包含平台特有的别名，
// 缺少可信的目录解析时，只在全库引用均为规范格式后才允许回收。
const SAFE_ATTACHMENT: &str = "
    a.ref_count = 0
    AND NOT EXISTS (
        SELECT 1 FROM attachment_references r WHERE r.attachment_id = a.attachment_id
    )
    AND NOT EXISTS (
        SELECT 1 FROM attachments legacy
        WHERE NOT COALESCE(
            typeof(legacy.content_digest) = 'text'
            AND length(CAST(legacy.content_digest AS BLOB)) = 64
            AND length(legacy.content_digest) = 64
            AND legacy.content_digest NOT GLOB '*[^0-9a-f]*'
            AND legacy.storage_reference = 'attachments/' || legacy.content_digest,
            FALSE
        )
    )
";

pub(super) fn is_canonical_reference(reference: &str, digest: &str) -> bool {
    reference.strip_prefix("attachments/") == Some(digest) && is_file_digest(digest)
}

pub(crate) fn is_file_digest(digest: &str) -> bool {
    digest.len() == 64
        && digest
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
fn check_running(cancelled: &mut impl FnMut() -> bool) -> std::io::Result<()> {
    if cancelled() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::Interrupted,
            "attachment cleanup cancelled",
        ));
    }
    Ok(())
}

/// 供受信任的回收任务使用的版本化认领。文件名是从持久内容摘要解析的单个路径组件。
pub struct AttachmentGcClaim {
    job_id: String,
    attachment_id: String,
    file_name: String,
    attempt: i64,
    store: Weak<Mutex<Connection>>,
}

impl AttachmentGcClaim {
    pub fn file_name(&self) -> &str {
        &self.file_name
    }
}

impl SqliteStore {
    /// 仅认领已到期、没有有效引用且路径与内容摘要一致的附件。
    pub fn claim_attachment_gc(&self, now: &str) -> StorageResult<Option<AttachmentGcClaim>> {
        // 预先持久化 Deleting 围栏，避免掉电后文件已删除但数据库仍允许添加引用。
        let mut cancelled_jobs = 0usize;
        let claim = self.with_durable_transaction(|transaction| {
            require_time(transaction, now)?;
            let next = transaction
                .query_row(
                    &format!(
                        "SELECT j.job_id, a.attachment_id, a.content_digest, j.attempts
                 FROM attachment_gc_jobs j JOIN attachments a USING (attachment_id)
                 WHERE j.state = 'Pending' AND j.attempts BETWEEN 0 AND 9223372036854775806
                   AND julianday(j.eligible_at) <= julianday(?1)
                   AND julianday(a.delete_after) <= julianday(?1)
                   AND a.state IN ('PendingDelete', 'Deleting') AND {SAFE_ATTACHMENT}
                   AND NOT EXISTS (
                       SELECT 1 FROM attachment_gc_jobs active
                       WHERE active.attachment_id = a.attachment_id AND active.state = 'Claimed'
                   )
                 ORDER BY julianday(j.eligible_at), j.job_id LIMIT 1"
                    ),
                    [now],
                    |row| {
                        Ok(AttachmentGcClaim {
                            job_id: row.get(0)?,
                            attachment_id: row.get(1)?,
                            file_name: row.get(2)?,
                            attempt: row.get::<_, i64>(3)? + 1,
                            store: Arc::downgrade(&self.connection),
                        })
                    },
                )
                .optional()?;
            let Some(claim) = next else {
                return Ok(None);
            };
            transaction.execute(
                "UPDATE attachments SET state = 'Deleting' WHERE attachment_id = ?1",
                [&claim.attachment_id],
            )?;
            transaction.execute(
                "UPDATE attachment_gc_jobs SET state = 'Claimed', attempts = ?2, last_error = NULL
                 WHERE job_id = ?1",
                params![claim.job_id, claim.attempt],
            )?;
            // 旧版本可能留下同一附件的多个待回收任务。后续重试只能排入本次认领的任务。
            cancelled_jobs = transaction.execute(
                "UPDATE attachment_gc_jobs SET state = 'Cancelled', last_error = NULL
                 WHERE attachment_id = ?1 AND state = 'Pending'",
                [&claim.attachment_id],
            )?;
            Ok(Some(claim))
        })?;
        if cancelled_jobs > 0 {
            // 事务已提交，只记录受影响行数。
            agent_telemetry::event!(Debug, "duplicate_pending_attachment_gc_jobs_cancelled");
            tracing::debug!(
                target: LOG_TARGET,
                attachment_gc_jobs = cancelled_jobs,
                "duplicate_pending_attachment_gc_jobs_cancelled"
            );
        }
        Ok(claim)
    }

    /// 文件操作失败时记录本轮结果并持久安排下一轮。附件继续处于回收状态。
    pub fn defer_attachment_gc(
        &self,
        claim: &AttachmentGcClaim,
        occurred_at: &str,
        retry_at: &str,
    ) -> StorageResult<()> {
        self.require_claim_store(claim)?;
        self.with_transaction(|transaction| {
            require_retry_time(transaction, occurred_at, retry_at)?;
            require_claim(transaction, claim)?;
            transaction.execute(
                "UPDATE attachment_gc_jobs
                 SET state = 'Pending', eligible_at = ?2, last_error = 'file_operation_failed'
                 WHERE job_id = ?1",
                params![claim.job_id, retry_at],
            )?;
            append_result(transaction, claim, occurred_at, "retry")
        })
    }

    /// 文件已安全移除后调用。账本与元数据在同一次事务中回收并保留审计。
    pub fn finish_attachment_gc(
        &self,
        claim: &AttachmentGcClaim,
        occurred_at: &str,
    ) -> StorageResult<()> {
        self.require_claim_store(claim)?;
        self.with_transaction(|transaction| {
            require_time(transaction, occurred_at)?;
            require_claim(transaction, claim)?;
            append_result(transaction, claim, occurred_at, "removed")?;
            transaction.execute(
                "DELETE FROM attachment_gc_jobs WHERE attachment_id = ?1",
                [&claim.attachment_id],
            )?;
            transaction.execute(
                "DELETE FROM attachments WHERE attachment_id = ?1",
                [&claim.attachment_id],
            )?;
            Ok(())
        })
    }

    fn require_claim_store(&self, claim: &AttachmentGcClaim) -> StorageResult<()> {
        if !claim.store.ptr_eq(&Arc::downgrade(&self.connection)) {
            return Err(StorageError::Conflict(
                "attachment GC claim belongs to another store".into(),
            ));
        }
        Ok(())
    }
}

fn require_time(connection: &Connection, timestamp: &str) -> StorageResult<()> {
    let valid: bool = connection.query_row(
        "SELECT strftime('%Y-%m-%dT%H:%M:%fZ', ?1, '+90 days') IS NOT NULL",
        [timestamp],
        |row| row.get(0),
    )?;
    if !valid {
        return Err(StorageError::Conflict("invalid attachment GC time".into()));
    }
    Ok(())
}

fn require_retry_time(connection: &Connection, now: &str, retry_at: &str) -> StorageResult<()> {
    require_time(connection, now)?;
    require_time(connection, retry_at)?;
    let later: bool = connection.query_row(
        "SELECT julianday(?1) < julianday(?2)",
        params![now, retry_at],
        |row| row.get(0),
    )?;
    if !later {
        return Err(StorageError::Conflict(
            "attachment GC retry must be in the future".into(),
        ));
    }
    Ok(())
}

fn require_claim(connection: &Connection, claim: &AttachmentGcClaim) -> StorageResult<()> {
    let current: bool = connection.query_row(
        &format!(
            "SELECT EXISTS(
            SELECT 1 FROM attachment_gc_jobs j JOIN attachments a USING (attachment_id)
            WHERE j.job_id = ?1 AND j.attempts = ?2 AND a.attachment_id = ?3
              AND j.state = 'Claimed' AND a.state = 'Deleting'
              AND a.content_digest = ?4 AND {SAFE_ATTACHMENT}
         )"
        ),
        params![
            claim.job_id,
            claim.attempt,
            claim.attachment_id,
            claim.file_name
        ],
        |row| row.get(0),
    )?;
    if !current {
        return Err(StorageError::Conflict(
            "attachment GC claim is no longer current".into(),
        ));
    }
    Ok(())
}

fn append_result(
    connection: &Connection,
    claim: &AttachmentGcClaim,
    occurred_at: &str,
    decision: &str,
) -> StorageResult<()> {
    let audit_id: String = connection.query_row(
        "SELECT 'attachment-gc:' || lower(hex(randomblob(16)))",
        [],
        |row| row.get(0),
    )?;
    let details_digest = format!("{:x}", Sha256::digest(decision.as_bytes()));
    // 审计数据使用受控常量和摘要，不记录附件内容或实际路径。
    connection.execute(
        "INSERT INTO audit_records (
             audit_id, occurred_at, trace_id, request_id, subject_id,
             action, resource, decision, details_digest, retention_until
         ) VALUES (
             ?1, strftime('%Y-%m-%dT%H:%M:%fZ', ?2), ?1, ?1, 'system',
             'attachment.gc', ?3, ?4, ?5, strftime('%Y-%m-%dT%H:%M:%fZ', ?2, '+90 days')
         )",
        params![
            audit_id,
            occurred_at,
            claim.attachment_id,
            decision,
            details_digest
        ],
    )?;
    Ok(())
}
