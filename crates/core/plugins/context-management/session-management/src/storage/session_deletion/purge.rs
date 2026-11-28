//! 按外键顺序清理业务数据。所有语句由上层确认事务共同提交。

use super::{SessionDeletion, command_digest};
use crate::storage::StorageResult;
use rusqlite::{Transaction, params};
use sha2::{Digest, Sha256};

pub(super) fn has_unmanaged_data(tx: &Transaction<'_>, session_id: &str) -> StorageResult<bool> {
    Ok(tx.query_row(
        "SELECT EXISTS(
           SELECT 1 FROM invocations i JOIN turns t USING(turn_id) WHERE t.session_id = ?1
             AND ((i.result_reference IS NOT NULL AND NOT EXISTS(
                      SELECT 1 FROM managed_artifact_invocations m WHERE m.invocation_id=i.invocation_id))
                  OR i.phase IN ('Started', 'Running') OR i.side_effect_state = 'OutcomeUnknown')
           UNION ALL SELECT 1 FROM turns WHERE session_id = ?1 AND active_invocation_id IS NOT NULL
           UNION ALL SELECT 1 FROM messages WHERE session_id = ?1 AND content_reference IS NOT NULL
           UNION ALL SELECT 1 FROM events WHERE session_id = ?1 AND payload_reference IS NOT NULL
           UNION ALL SELECT 1 FROM queue_entries q WHERE q.session_id = ?1
             AND (q.state NOT IN ('Completed','Cancelled','Failed') OR 1 <> (
                SELECT COUNT(*) FROM turn_queue_links l JOIN turns t USING(turn_id)
                WHERE l.queue_entry_id = q.queue_entry_id AND t.session_id = q.session_id
                  AND t.state IN ('Completed','Cancelled','Failed')
             ))
         )",
        [session_id],
        |row| row.get(0),
    )?)
}

pub(super) fn session_data(tx: &Transaction<'_>, session_id: &str) -> StorageResult<()> {
    const CLEANUP: &[&str] = &[
        // 外部内容表的 FTS5 删除指令需要先读取原正文；已软删除的文档已经没有索引词项。
        "INSERT INTO memory_documents_fts(memory_documents_fts, rowid, content)
         SELECT 'delete', rowid, content FROM memory_documents
         WHERE session_id = ?1 AND deleted_at IS NULL",
        "DELETE FROM memory_documents WHERE session_id = ?1",
        "DELETE FROM notification_acknowledgements WHERE notification_id IN (
             SELECT n.notification_id FROM notifications n JOIN events e USING(event_id)
             WHERE e.session_id = ?1
         )",
        "DELETE FROM notifications WHERE event_id IN (SELECT event_id FROM events WHERE session_id = ?1)",
        "DELETE FROM audit_records WHERE session_id = ?1
            OR turn_id IN (SELECT turn_id FROM turns WHERE session_id = ?1)
            OR approval_id IN (SELECT approval_id FROM approval_requests WHERE session_id = ?1)",
        "DELETE FROM checkpoints WHERE turn_id IN (SELECT turn_id FROM turns WHERE session_id = ?1)",
        "DELETE FROM approval_requests WHERE session_id = ?1",
        "DELETE FROM turn_control_receipts WHERE turn_id IN (SELECT turn_id FROM turns WHERE session_id = ?1)",
        "DELETE FROM turn_admission_receipts WHERE turn_id IN (SELECT turn_id FROM turns WHERE session_id = ?1)",
        "DELETE FROM event_cursors WHERE session_id = ?1",
        "DELETE FROM snapshots WHERE session_id = ?1",
        "DELETE FROM messages WHERE session_id = ?1",
        "DELETE FROM events WHERE session_id = ?1",
        "DELETE FROM invocations WHERE turn_id IN (SELECT turn_id FROM turns WHERE session_id = ?1)",
        "DELETE FROM queue_entries WHERE session_id = ?1",
        "DELETE FROM turns WHERE session_id = ?1",
        "DELETE FROM session_branches WHERE session_id = ?1",
        "DELETE FROM session_create_receipts WHERE session_id = ?1",
    ];
    for sql in CLEANUP {
        tx.execute(sql, [session_id])?;
    }
    Ok(())
}

pub(super) fn audit(
    tx: &Transaction<'_>,
    command: SessionDeletion<'_>,
    version: i64,
) -> StorageResult<()> {
    let resource_digest = format!("{:x}", Sha256::digest(command.session_id.as_bytes()));
    let request_digest = command_digest(command)?;
    let audit_id = format!("session-delete:{resource_digest}");
    // 保留主体和范围的最小审计。正文、原始令牌和关联资源路径不进入新记录。
    tx.execute(
        "INSERT INTO audit_records(audit_id, occurred_at, trace_id, request_id, subject_id,
            action, resource, decision, details_digest, retention_until)
         VALUES (?1, strftime('%Y-%m-%dT%H:%M:%fZ','now'), ?2, ?2, ?3,
            'session.delete', ?4, 'deleted', ?2, strftime('%Y-%m-%dT%H:%M:%fZ','now','+90 days'))",
        params![audit_id, request_digest, command.owner_id, resource_digest],
    )?;
    crate::storage::notifications::publish_committed_notice(
        tx,
        &audit_id,
        command.owner_id,
        "session_deleted",
        &resource_digest,
        version,
    )
}
