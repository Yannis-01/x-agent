//! 清理已删除会话的产物。物理读取和改名在数据库事务之外执行。

use super::{
    AttachmentCleanupOutcome, AttachmentGcSweepReport, SqliteStore, StorageError, StorageResult,
    is_file_digest, require_retry_time,
};
use rusqlite::{OptionalExtension, params};
use sha2::{Digest, Sha256};

const MAX_BATCH: usize = 32;

/// 日志 target。
const LOG_TARGET: &str = "codeagent_storage";

struct ArtifactClaim {
    id: String,
    digest: String,
    attempt: i64,
}

impl SqliteStore {
    /// 仅由持有实例锁且无活动清理批次的服务调用。
    pub fn recover_session_artifact_gc(&self) -> StorageResult<()> {
        let reset = self.with_transaction(|tx| {
            let reset = tx.execute(
                "UPDATE session_artifact_gc_jobs SET state='Pending' WHERE state='Claimed'",
                [],
            )?;
            Ok(reset)
        })?;
        if reset > 0 {
            // 事务已结束，只记录受影响行数。
            agent_telemetry::event!(
                Info,
                "session_artifact_gc_claims_reset_from_interrupted_batch",
            );
            tracing::info!(
                target: LOG_TARGET,
                attachment_gc_jobs = reset,
                "session_artifact_gc_claims_reset_from_interrupted_batch"
            );
        }
        Ok(())
    }

    pub fn sweep_session_artifact_gc(
        &self,
        now: &str,
        retry_at: &str,
        mut stopped: impl FnMut() -> bool,
        mut remove: impl FnMut(&str, &str) -> AttachmentCleanupOutcome,
    ) -> StorageResult<AttachmentGcSweepReport> {
        self.with_read_connection(|db| require_retry_time(db, now, retry_at))?;
        let mut report = AttachmentGcSweepReport::default();
        for _ in 0..MAX_BATCH {
            if stopped() {
                break;
            }
            let Some(claim) = self.claim_session_artifact(now)? else {
                break;
            };
            let removed =
                !stopped() && remove(&claim.id, &claim.digest) == AttachmentCleanupOutcome::Removed;
            self.settle_session_artifact(&claim, now, retry_at, removed)?;
            if removed {
                report.removed += 1;
            } else {
                report.deferred += 1;
            }
        }
        Ok(report)
    }

    fn claim_session_artifact(&self, now: &str) -> StorageResult<Option<ArtifactClaim>> {
        self.with_durable_transaction(|tx| {
            let next = tx
                .query_row(
                    "UPDATE session_artifact_gc_jobs SET state='Claimed', attempts=attempts+1
                 WHERE artifact_id = (SELECT artifact_id FROM session_artifact_gc_jobs
                   WHERE state='Pending' AND attempts<9223372036854775807
                     AND julianday(eligible_at)<=julianday(?1)
                     AND length(CAST(artifact_id AS BLOB))=64 AND artifact_id NOT GLOB '*[^0-9a-f]*'
                     AND length(CAST(content_digest AS BLOB))=64 AND content_digest NOT GLOB '*[^0-9a-f]*'
                   ORDER BY julianday(eligible_at), artifact_id LIMIT 1)
                 RETURNING artifact_id, content_digest, attempts",
                    [now],
                    |row| {
                        Ok(ArtifactClaim {
                            id: row.get(0)?,
                            digest: row.get(1)?,
                            attempt: row.get(2)?,
                        })
                    },
                )
                .optional()?;
            if next
                .as_ref()
                .is_some_and(|claim| !is_file_digest(&claim.id) || !is_file_digest(&claim.digest))
            {
                return Err(StorageError::Conflict(
                    "invalid session artifact cleanup identity".into(),
                ));
            }
            Ok(next)
        })
    }

    fn settle_session_artifact(
        &self,
        claim: &ArtifactClaim,
        now: &str,
        retry_at: &str,
        removed: bool,
    ) -> StorageResult<()> {
        self.with_transaction(|tx| {
            let changed = if removed {
                tx.execute(
                    "DELETE FROM session_artifact_gc_jobs
                     WHERE artifact_id=?1 AND content_digest=?2 AND attempts=?3 AND state='Claimed'",
                    params![claim.id, claim.digest, claim.attempt],
                )?
            } else {
                tx.execute(
                    "UPDATE session_artifact_gc_jobs SET state='Pending', eligible_at=?4
                     WHERE artifact_id=?1 AND content_digest=?2 AND attempts=?3 AND state='Claimed'",
                    params![claim.id, claim.digest, claim.attempt, retry_at],
                )?
            };
            if changed != 1 {
                return Err(StorageError::Conflict("session artifact cleanup claim changed".into()));
            }
            let decision = if removed { "removed" } else { "retry" };
            let audit_id: String = tx.query_row(
                "SELECT 'session-artifact-gc:' || lower(hex(randomblob(16)))", [], |row| row.get(0)
            )?;
            tx.execute(
                "INSERT INTO audit_records(audit_id, occurred_at, trace_id, request_id, subject_id,
                      action, resource, decision, details_digest, retention_until)
                 VALUES (?1, ?2, ?1, ?1, 'system', 'session.artifact_gc', ?3, ?4, ?5,
                         strftime('%Y-%m-%dT%H:%M:%fZ', ?2, '+90 days'))",
                params![audit_id, now, claim.id, decision, format!("{:x}", Sha256::digest(decision.as_bytes()))],
            )?;
            Ok(())
        })
    }
}
