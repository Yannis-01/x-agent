//! 摘要绑定预览时将被删除的持久视图，避免确认后误删新写入的内容。

use crate::storage::StorageResult;
use rusqlite::Transaction;
use sha2::{Digest, Sha256};

const PROJECTION: &[&str] = &[
    "SELECT json_array(branch_id, parent_branch_id, fork_event_id, config_snapshot_id)
     FROM session_branches WHERE session_id = ?1 ORDER BY branch_id",
    "SELECT json_array(turn_id, branch_id, state, state_version)
     FROM turns WHERE session_id = ?1 ORDER BY turn_id",
    "SELECT json_array(i.invocation_id, i.plugin_id, i.plugin_version, i.phase, i.side_effect_state,
                       i.request_digest, i.result_reference, x.package_digest, x.capability, x.action)
     FROM invocations i JOIN turns t USING(turn_id)
     LEFT JOIN external_invocation_targets x USING(invocation_id)
     WHERE t.session_id = ?1 ORDER BY i.invocation_id",
    "SELECT json_array(message_id, content_digest)
     FROM messages WHERE session_id = ?1 ORDER BY message_id",
    "SELECT json_array(event_id, sequence, payload_digest)
     FROM events WHERE session_id = ?1 ORDER BY sequence",
    "SELECT json_array(document_id, content_digest, updated_at, deleted_at)
     FROM memory_documents WHERE session_id = ?1 ORDER BY document_id",
    "SELECT json_array(attachment_id, turn_id, invocation_id, reference_kind)
     FROM attachment_references WHERE session_id = ?1 ORDER BY attachment_id, reference_kind",
];

pub(super) fn digest(tx: &Transaction<'_>, session_id: &str) -> StorageResult<String> {
    let mut digest = Sha256::new();
    for (table, sql) in PROJECTION.iter().enumerate() {
        let mut statement = tx.prepare_cached(sql)?;
        let mut rows = statement.query([session_id])?;
        digest.update((table as u64).to_be_bytes());
        while let Some(row) = rows.next()? {
            // 分隔记录并写入长度，不保留正文或引用内容。
            let projection: String = row.get(0)?;
            digest.update((projection.len() as u64).to_be_bytes());
            digest.update(projection.as_bytes());
        }
        digest.update(0_u64.to_be_bytes());
    }
    Ok(format!("{:x}", digest.finalize()))
}
