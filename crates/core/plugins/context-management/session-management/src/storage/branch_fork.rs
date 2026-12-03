//! 分支切点必须能够定位到已提交的父分支事实。

use crate::storage::{StorageError, StorageResult};
use context_management_contracts::{SessionBranchCatalog, SessionBranchEntry};
use rusqlite::{Transaction, params};

pub(super) fn catalog(
    transaction: &Transaction<'_>,
    session_id: &str,
) -> StorageResult<SessionBranchCatalog> {
    let last_sequence = transaction.query_row(
        "SELECT COALESCE(MAX(sequence),0) FROM events WHERE session_id=?1",
        [session_id],
        |row| row.get(0),
    )?;
    // 最近切点只取同一会话同一分支的 v1 Turn 事实或分支自身的创建事实。
    let mut query = transaction.prepare_cached(
        "WITH turn_head AS (
             SELECT t.branch_id, MAX(e.sequence) AS sequence FROM events e
             JOIN turns t ON t.session_id=e.session_id AND t.turn_id=e.turn_id
             WHERE e.session_id=?1 AND e.event_version=1 GROUP BY t.branch_id
         )
         SELECT b.branch_id, b.parent_branch_id,
            COALESCE(CASE WHEN created.sequence > COALESCE(h.sequence, 0)
                         THEN created.event_id ELSE head.event_id END, 'genesis')
         FROM session_branches b
         LEFT JOIN turn_head h ON h.branch_id=b.branch_id
         LEFT JOIN events head ON head.session_id=b.session_id AND head.sequence=h.sequence
         LEFT JOIN events created ON created.session_id=b.session_id
              AND created.event_id='branch:' || b.branch_id || ':created'
              AND created.event_type='BranchCreated' AND created.event_version=1 AND created.turn_id IS NULL
         WHERE b.session_id=?1 ORDER BY b.branch_id COLLATE BINARY",
    )?;
    let branches = query
        .query_map([session_id], |row| {
            Ok(SessionBranchEntry {
                branch_id: row.get(0)?,
                parent_branch_id: row.get(1)?,
                latest_fork_event_id: row.get(2)?,
            })
        })?
        .collect::<Result<_, _>>()?;
    Ok(SessionBranchCatalog {
        last_sequence,
        branches,
    })
}

pub(super) fn verify_cut(
    transaction: &Transaction<'_>,
    session_id: &str,
    parent: Option<&str>,
    event_id: &str,
) -> StorageResult<()> {
    // genesis 对应一个没有已继承对话的分支，兼容省略切点的请求。
    if event_id == "genesis" {
        return Ok(());
    }
    let valid: bool = transaction.query_row(
        "SELECT EXISTS(
            SELECT 1 FROM events e
            LEFT JOIN turns t ON t.session_id = e.session_id AND t.turn_id = e.turn_id
            WHERE e.session_id = ?1 AND e.event_id = ?2 AND e.event_version = 1
              AND (t.branch_id = ?3 OR (e.event_type = 'BranchCreated'
                AND e.turn_id IS NULL AND e.event_id = 'branch:' || ?3 || ':created'))
        )",
        params![session_id, event_id, parent],
        |row| row.get(0),
    )?;
    if !valid {
        return Err(StorageError::NotFound("parent branch cut".into()));
    }
    Ok(())
}
