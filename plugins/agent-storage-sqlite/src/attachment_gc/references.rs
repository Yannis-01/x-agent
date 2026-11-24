//! 附件登记、引用计数及宽限期队列。

use super::{
    SAFE_ATTACHMENT, SqliteStore, StorageError, StorageResult, is_canonical_reference, require_time,
};
use rusqlite::{OptionalExtension, Transaction, params};

impl SqliteStore {
    #[allow(clippy::too_many_arguments)]
    pub fn create_attachment(
        &self,
        attachment_id: &str,
        owner_id: &str,
        storage_reference: &str,
        content_digest: &str,
        size_bytes: i64,
        media_type: &str,
        created_at: &str,
    ) -> StorageResult<()> {
        if !is_canonical_reference(storage_reference, content_digest) {
            return Err(StorageError::Conflict(
                "attachment requires a canonical SHA-256 storage reference".into(),
            ));
        }
        if size_bytes < 0 {
            return Err(StorageError::Conflict(
                "attachment size must be non-negative".into(),
            ));
        }
        self.with_transaction(|transaction| {
            let inserted = transaction.execute(
                "INSERT INTO attachments (
                     attachment_id, owner_id, storage_reference, content_digest,
                     size_bytes, media_type, state, created_at
                 )
                 SELECT ?1, ?2, ?3, ?4, ?5, ?6, 'Available', ?7
                 WHERE NOT EXISTS (
                     SELECT 1 FROM attachments
                     WHERE storage_reference = ?3
                        OR (state = 'Deleting' AND lower(replace(storage_reference, char(92), '/')) = ?3)
                 )",
                params![attachment_id, owner_id, storage_reference, content_digest, size_bytes, media_type, created_at],
            )?;
            if inserted != 1 {
                return Err(StorageError::Conflict("attachment path is already reserved".into()));
            }
            Ok(())
        })
    }

    pub fn add_attachment_reference(
        &self,
        attachment_id: &str,
        session_id: &str,
        turn_id: Option<&str>,
        invocation_id: Option<&str>,
        reference_kind: &str,
        created_at: &str,
    ) -> StorageResult<()> {
        self.with_transaction(|transaction| {
            // 归属、持久引用计数和回收状态在同一个写事务中核对。
            let changed = transaction.execute(
                "UPDATE attachments SET ref_count = ref_count + 1, state = 'Available', delete_after = NULL
                 WHERE attachment_id = ?1 AND state IN ('Available', 'PendingDelete')
                   AND ref_count < 9223372036854775807
                   AND ref_count = (
                       SELECT COUNT(*) FROM attachment_references r WHERE r.attachment_id = ?1
                   )
                   AND EXISTS (
                       SELECT 1 FROM sessions s JOIN workspaces w USING(workspace_id)
                       WHERE s.session_id = ?2 AND w.owner_id = attachments.owner_id
                   )
                   AND (?3 IS NULL OR EXISTS (
                       SELECT 1 FROM turns t WHERE t.turn_id = ?3 AND t.session_id = ?2
                   ))
                   AND (?4 IS NULL OR EXISTS (
                       SELECT 1 FROM invocations i JOIN turns t USING(turn_id)
                       WHERE i.invocation_id = ?4 AND t.session_id = ?2
                         AND (?3 IS NULL OR i.turn_id = ?3)
                   ))",
                params![attachment_id, session_id, turn_id, invocation_id],
            )?;
            if changed != 1 {
                return Err(StorageError::Conflict(
                    "attachment reference is unavailable or has a conflicting scope".into(),
                ));
            }
            transaction.execute(
                "INSERT INTO attachment_references(attachment_id, session_id, turn_id, invocation_id, reference_kind, created_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![attachment_id, session_id, turn_id, invocation_id, reference_kind, created_at],
            )?;
            transaction.execute(
                "UPDATE attachment_gc_jobs SET state = 'Cancelled', last_error = NULL
                 WHERE attachment_id = ?1 AND state = 'Pending'",
                [attachment_id],
            )?;
            Ok(())
        })
    }

    pub fn remove_attachment_reference(
        &self,
        attachment_id: &str,
        session_id: &str,
        reference_kind: &str,
        eligible_at: &str,
    ) -> StorageResult<()> {
        self.with_transaction(|transaction| {
            // 宽限期必须可以参与 SQLite 时间比较，否则零引用任务永远不会被认领。
            require_time(transaction, eligible_at)?;
            let deleted = transaction.execute(
            "DELETE FROM attachment_references WHERE attachment_id = ?1 AND session_id = ?2 AND reference_kind = ?3",
            params![attachment_id, session_id, reference_kind],
            )?;
            if deleted == 0 {
                return Err(StorageError::NotFound(format!(
                    "attachment reference {attachment_id}/{session_id}/{reference_kind}"
                )));
            }
            account_removed_references(transaction, attachment_id, 1, eligible_at).map(|_| ())
        })
    }
}

/// 会话删除先解绑所有分支的引用。其他会话仍引用的文件继续可用。
pub(crate) fn release_session_references(
    tx: &Transaction<'_>,
    session_id: &str,
    eligible_at: &str,
) -> StorageResult<()> {
    require_time(tx, eligible_at)?;
    let targets = {
        let mut rows = tx.prepare(
            "SELECT attachment_id, COUNT(*) FROM attachment_references
             WHERE session_id = ?1 GROUP BY attachment_id ORDER BY attachment_id",
        )?;
        rows.query_map([session_id], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
        })?
        .collect::<Result<Vec<_>, _>>()?
    };
    tx.execute(
        "DELETE FROM attachment_references WHERE session_id = ?1",
        [session_id],
    )?;
    for (attachment_id, removed) in targets {
        let remaining = account_removed_references(tx, &attachment_id, removed, eligible_at)?;
        if remaining == 0 {
            let reclaimable: bool = tx.query_row(
                &format!("SELECT EXISTS(SELECT 1 FROM attachments a WHERE a.attachment_id=?1 AND {SAFE_ATTACHMENT})"),
                [&attachment_id],
                |row| row.get(0),
            )?;
            if !reclaimable {
                return Err(unsafe_reference());
            }
        }
    }
    Ok(())
}

/// 无法确定归属的历史引用不得转换为删除文件的授权。
pub(crate) fn verify_session_references(
    tx: &Transaction<'_>,
    session_id: &str,
) -> StorageResult<()> {
    let mut statement = tx.prepare(
        "SELECT a.storage_reference, a.content_digest,
                a.attachment_id IS NOT NULL AND a.owner_id = w.owner_id
                  AND a.ref_count = (SELECT COUNT(*) FROM attachment_references x
                                     WHERE x.attachment_id = r.attachment_id)
                  AND (r.turn_id IS NULL OR EXISTS (
                        SELECT 1 FROM turns t WHERE t.turn_id=r.turn_id AND t.session_id=r.session_id))
                  AND (r.invocation_id IS NULL OR EXISTS (
                        SELECT 1 FROM invocations i JOIN turns t USING(turn_id)
                        WHERE i.invocation_id=r.invocation_id AND t.session_id=r.session_id
                          AND (r.turn_id IS NULL OR i.turn_id=r.turn_id))),
                a.ref_count = (SELECT COUNT(*) FROM attachment_references x
                               WHERE x.attachment_id=r.attachment_id AND x.session_id=r.session_id)
         FROM attachment_references r
         LEFT JOIN attachments a USING (attachment_id)
         JOIN sessions s USING (session_id) JOIN workspaces w USING (workspace_id)
         WHERE r.session_id = ?1",
    )?;
    let mut rows = statement.query([session_id])?;
    let mut needs_gc = false;
    while let Some(row) = rows.next()? {
        if !row.get::<_, bool>(2)? {
            return Err(unsafe_reference());
        }
        let reference: String = row.get(0)?;
        let digest: String = row.get(1)?;
        if !is_canonical_reference(&reference, &digest) {
            return Err(unsafe_reference());
        }
        needs_gc |= row.get::<_, bool>(3)?;
    }
    if needs_gc {
        // 旧非规范记录可能指向其他规范路径，当前 GC 会保守地停收整库。
        let mut statement =
            tx.prepare("SELECT storage_reference, content_digest FROM attachments")?;
        let mut attachments = statement.query([])?;
        while let Some(row) = attachments.next()? {
            let reference: String = row.get(0)?;
            let digest: String = row.get(1)?;
            if !is_canonical_reference(&reference, &digest) {
                return Err(unsafe_reference());
            }
        }
    }
    Ok(())
}

fn unsafe_reference() -> StorageError {
    StorageError::Conflict("session attachment reference cannot be reclaimed safely".into())
}

fn account_removed_references(
    tx: &Transaction<'_>,
    attachment_id: &str,
    removed: i64,
    eligible_at: &str,
) -> StorageResult<i64> {
    let count: i64 = tx
        .query_row(
            "UPDATE attachments SET ref_count = ref_count - ?2
         WHERE attachment_id = ?1 AND state = 'Available'
           AND ref_count = ?2 + (
               SELECT COUNT(*) FROM attachment_references WHERE attachment_id = ?1
           )
         RETURNING ref_count",
            params![attachment_id, removed],
            |row| row.get(0),
        )
        .optional()?
        .ok_or_else(|| StorageError::Conflict("attachment reference count changed".into()))?;
    if count == 0 {
        let job_id = format!("gc-{attachment_id}-{eligible_at}");
        let scheduled = tx.execute(
            "INSERT INTO attachment_gc_jobs(job_id, attachment_id, eligible_at, state)
             VALUES (?1, ?2, ?3, 'Pending')
             ON CONFLICT(job_id) DO UPDATE SET state = 'Pending', last_error = NULL
             WHERE attachment_gc_jobs.state = 'Cancelled'
               AND attachment_gc_jobs.attachment_id = excluded.attachment_id",
            params![job_id, attachment_id, eligible_at],
        )?;
        if scheduled != 1 {
            return Err(StorageError::Conflict(
                "attachment recovery job conflicts".into(),
            ));
        }
        tx.execute(
            "UPDATE attachments SET state = 'PendingDelete', delete_after = ?2 WHERE attachment_id = ?1",
            params![attachment_id, eligible_at],
        )?;
    }
    Ok(count)
}
