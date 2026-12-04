//! Session 导出的持久视图。

use crate::storage::{
    StorageError, StorageResult, attachment_gc::is_canonical_reference,
    session_deletion::load_for_export,
};
pub use context_management_contracts::{
    ExportAttachment, SessionExportAudit, SessionExportSnapshot,
};
use rusqlite::{OptionalExtension, Transaction, params};
use sha2::{Digest, Sha256};

mod projection;
mod store;

fn snapshot(
    tx: &Transaction<'_>,
    session: &str,
    owner: &str,
    version: i64,
    maximum: usize,
) -> StorageResult<SessionExportSnapshot> {
    let (stored_session, stored_owner, state_version, metadata): (String, String, i64, String) = tx
        .query_row(
            "SELECT s.session_id, w.owner_id, s.state_version, json_object('session_id', s.session_id,
               'workspace_id', s.workspace_id, 'state', s.state, 'state_version', s.state_version,
               'config_snapshot_id', s.config_snapshot_id, 'created_at', s.created_at,
               'updated_at', s.updated_at, 'archived_at', s.archived_at)
             FROM sessions s JOIN workspaces w USING(workspace_id)
             WHERE s.session_id=?1 AND w.owner_id=?2",
            params![session, owner],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .optional()?
        .ok_or_else(|| StorageError::NotFound("session".into()))?;
    if state_version != version {
        return Err(conflict());
    }
    let mut total = metadata.len();
    let mut files = vec![("session.json", metadata.into_bytes())];
    for &(path, query) in projection::SECTIONS {
        let mut bytes = vec![b'['];
        let mut stmt = tx.prepare_cached(query)?;
        let mut rows = stmt.query([session])?;
        let mut count = 0;
        while let Some(row) = rows.next()? {
            let entry = row.get_ref(0)?.as_str().map_err(|_| conflict())?;
            count += 1;
            total = total.saturating_add(entry.len() + 1);
            if total > maximum || count > 10_000 {
                return Err(conflict());
            }
            if count != 1 {
                bytes.push(b',');
            }
            bytes.extend_from_slice(entry.as_bytes());
        }
        bytes.push(b']');
        total = total.saturating_add(2);
        files.push((path, bytes));
    }
    let mut attachments = Vec::new();
    let mut references = vec![b'['];
    let mut reference_count = 0;
    let mut stmt = tx.prepare_cached(projection::REFERENCES)?;
    let mut rows = stmt.query([session])?;
    while let Some(row) = rows.next()? {
        if !row.get::<_, bool>(4)? || reference_count >= 1024 {
            return Err(conflict());
        }
        let digest: String = row.get(0)?;
        // 保留 SQLite 读取错误，仅将旧库中不可表示的附件长度按元数据冲突处理。
        let size_bytes: i64 = row.get(1)?;
        let size = usize::try_from(size_bytes).map_err(|_| conflict())?;
        let media_type: String = row.get(2)?;
        let storage: String = row.get(3)?;
        if !is_canonical_reference(&storage, &digest)
            || media_type.len() > 256
            || !media_type.bytes().all(|byte| byte.is_ascii_graphic())
        {
            return Err(conflict());
        }
        if attachments
            .last()
            .is_none_or(|item: &ExportAttachment| item.digest != digest)
        {
            total = total.saturating_add(size);
            attachments.push(ExportAttachment {
                digest,
                size,
                media_type,
            });
        }
        let reference = row.get_ref(5)?.as_str().map_err(|_| conflict())?;
        total = total.saturating_add(reference.len() + 1);
        if total > maximum {
            return Err(conflict());
        }
        if reference_count != 0 {
            references.push(b',');
        }
        references.extend_from_slice(reference.as_bytes());
        reference_count += 1;
    }
    if total.saturating_add(2) > maximum {
        return Err(conflict());
    }
    references.push(b']');
    files.push(("references.json", references));
    let artifacts = load_for_export(tx, session, 1025)?;
    if artifacts.len() > 1024 {
        return Err(conflict());
    }
    let artifact_references = artifacts
        .iter()
        .map(|artifact| {
            serde_json::json!({
                "invocation_id": artifact.artifact_id,
                "path": artifact.export_path(),
                "sha256": artifact.content_digest,
            })
        })
        .collect::<Vec<_>>();
    let artifact_references = serde_json::to_vec(&artifact_references).map_err(|_| conflict())?;
    let used = total
        .saturating_add(2)
        .saturating_add(artifact_references.len());
    let remaining_content_bytes = maximum.checked_sub(used).ok_or_else(conflict)?;
    files.push(("artifacts.json", artifact_references));
    let mut hash = Sha256::new();
    for (_, bytes) in &files {
        hash.update((bytes.len() as u64).to_be_bytes());
        hash.update(bytes);
    }
    for attachment in &attachments {
        hash.update(attachment.digest.as_bytes());
        hash.update((attachment.size as u64).to_be_bytes());
        hash.update((attachment.media_type.len() as u64).to_be_bytes());
        hash.update(attachment.media_type.as_bytes());
    }
    Ok(SessionExportSnapshot {
        session: stored_session,
        owner: stored_owner,
        version: state_version,
        files,
        attachments,
        artifacts,
        remaining_content_bytes,
        digest: hash.finalize().into(),
    })
}

fn conflict() -> StorageError {
    StorageError::Conflict("session export version, contents or size conflicts".into())
}
