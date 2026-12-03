//! 对已确认的托管产物核对来源，并在删除账本前登记物理清理。

use crate::storage::{
    SqliteStore, StorageError, StorageResult, attachment_gc::is_file_digest,
    invocation_dispatch::has_unpublished_invocation_evidence,
};
use context_management_contracts::{
    ArtifactReadError, SessionArtifactEvidence, SessionArtifactReader, SessionArtifactScope,
};
use rusqlite::{Transaction, params};
use sha2::{Digest, Sha256};

pub use context_management_contracts::SessionArtifactEvidence as SessionArtifact;

impl SqliteStore {
    /// 在同一读事务中核对会话归属，再列出有审批和发布证据的托管产物。
    pub fn session_artifact_page(
        &self,
        session: &str,
        owner: &str,
        after: Option<&str>,
        limit: u32,
    ) -> StorageResult<Vec<SessionArtifact>> {
        self.with_read_transaction(|tx| {
            require_owner(tx, session, owner)?;
            load_candidates(tx, session, true, i64::from(limit), after, None)
        })
    }

    /// 精确查找一个已发布产物，查询边界同时包含当前 Session 和主体。
    pub fn session_artifact(
        &self,
        session: &str,
        owner: &str,
        id: &str,
    ) -> StorageResult<SessionArtifact> {
        self.with_read_transaction(|tx| {
            require_owner(tx, session, owner)?;
            load_candidates(tx, session, true, 1, None, Some(id))?
                .pop()
                .ok_or_else(|| StorageError::NotFound("artifact".into()))
        })
    }
}

impl SessionArtifactReader for SqliteStore {
    fn list_artifacts(
        &self,
        scope: SessionArtifactScope<'_>,
        after: Option<&str>,
        limit: u32,
    ) -> Result<Vec<SessionArtifactEvidence>, ArtifactReadError> {
        self.session_artifact_page(scope.session_id, scope.owner_id, after, limit)
            .map_err(read_error)
    }

    fn read_artifact(
        &self,
        scope: SessionArtifactScope<'_>,
        artifact_id: &str,
    ) -> Result<SessionArtifactEvidence, ArtifactReadError> {
        self.session_artifact(scope.session_id, scope.owner_id, artifact_id)
            .map_err(read_error)
    }
}

fn read_error(error: StorageError) -> ArtifactReadError {
    match error {
        StorageError::NotFound(_) => ArtifactReadError::NotFound,
        StorageError::Conflict(_) => ArtifactReadError::Conflict,
        _ => ArtifactReadError::Unavailable,
    }
}

fn require_owner(tx: &Transaction<'_>, session: &str, owner: &str) -> StorageResult<()> {
    let allowed: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM sessions JOIN workspaces USING(workspace_id)
                       WHERE session_id=?1 AND owner_id=?2)",
        params![session, owner],
        |row| row.get(0),
    )?;
    if allowed {
        Ok(())
    } else {
        Err(StorageError::NotFound("session".into()))
    }
}

pub(super) fn load(tx: &Transaction<'_>, session_id: &str) -> StorageResult<Vec<SessionArtifact>> {
    load_candidates(tx, session_id, false, i64::MAX, None, None)
}

/// 只尝试导出声称已经完成的产物。进行中和未发布的调用仍保留其调用摘要。
pub(crate) fn load_for_export(
    tx: &Transaction<'_>,
    session_id: &str,
    cap: i64,
) -> StorageResult<Vec<SessionArtifact>> {
    load_candidates(tx, session_id, true, cap, None, None)
}

fn load_candidates(
    tx: &Transaction<'_>,
    session_id: &str,
    completed_only: bool,
    cap: i64,
    after: Option<&str>,
    exact: Option<&str>,
) -> StorageResult<Vec<SessionArtifact>> {
    let mut statement = tx.prepare(
        "SELECT i.invocation_id, i.idempotency_key, i.request_digest,
            i.kind IN ('Tool', 'Executor') AND i.phase = 'Completed' AND i.side_effect_state = 'Completed'
              AND i.result_reference IS ('artifact:' || i.invocation_id || ':' || i.request_digest)
              AND EXISTS (
                SELECT 1 FROM approval_requests r
                JOIN http_approval_bindings b USING(approval_id)
                JOIN audit_records a USING(approval_id)
                JOIN sessions s ON s.session_id=r.session_id JOIN workspaces w USING(workspace_id)
                WHERE r.approval_id=i.idempotency_key AND r.turn_id=i.turn_id
                  AND r.session_id=t.session_id AND r.subject_id=w.owner_id
                  AND r.plugin_id=i.plugin_id AND r.parameter_digest=i.request_digest
                  AND r.state='Approved' AND r.decision='approved'
                  AND b.decision_idempotency_key IS NOT NULL
                  AND a.audit_id='approval-audit:' || r.approval_id
                  AND a.subject_id=r.subject_id AND a.session_id=r.session_id AND a.turn_id=r.turn_id
                  AND a.action='approval.respond' AND a.decision='approved'
                  AND a.details_digest=b.decision_digest
             ), i.phase = 'Failed' AND i.side_effect_state = 'NotPublished'
         FROM managed_artifact_invocations i JOIN turns t USING(turn_id)
         WHERE t.session_id=?1
           AND (?2=0 OR i.phase='Completed' OR i.side_effect_state='Completed')
           AND (?4 IS NULL OR i.invocation_id>?4)
           AND (?5 IS NULL OR i.invocation_id=?5)
         ORDER BY i.invocation_id LIMIT ?3",
    )?;
    let mut rows = statement.query(params![session_id, completed_only, cap, after, exact])?;
    let mut artifacts = Vec::new();
    while let Some(row) = rows.next()? {
        let id: String = row.get(0)?;
        let approval: Option<String> = row.get(1)?;
        let digest: String = row.get(2)?;
        if !is_file_digest(&digest)
            || !approval.is_some_and(|approval| {
                approval
                    .strip_prefix("approval-turn-")
                    .is_some_and(|suffix| {
                        suffix.len() == 32
                            && suffix
                                .bytes()
                                .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
                    })
                    && format!("{:x}", Sha256::digest(approval.as_bytes())) == id
            })
        {
            return Err(unverified());
        }
        if row.get::<_, bool>(4)? && has_unpublished_invocation_evidence(tx, &id, session_id)? {
            continue;
        }
        if !row.get::<_, bool>(3)? {
            return Err(unverified());
        }
        artifacts.push(SessionArtifact {
            artifact_id: id,
            content_digest: digest,
        });
    }
    Ok(artifacts)
}

pub(super) fn verify(
    tx: &Transaction<'_>,
    session_id: &str,
    verified: &[SessionArtifact],
) -> StorageResult<()> {
    if load(tx, session_id)? != verified {
        return Err(unverified());
    }
    Ok(())
}

pub(super) fn schedule_jobs(
    tx: &Transaction<'_>,
    verified: &[SessionArtifact],
    eligible_at: &str,
) -> StorageResult<()> {
    for artifact in verified {
        tx.execute(
            "INSERT INTO session_artifact_gc_jobs(artifact_id, content_digest, eligible_at, state)
             VALUES (?1, ?2, ?3, 'Pending')",
            params![artifact.artifact_id, artifact.content_digest, eligible_at],
        )?;
    }
    Ok(())
}

fn unverified() -> StorageError {
    StorageError::Conflict("session contains an unverified artifact".into())
}
