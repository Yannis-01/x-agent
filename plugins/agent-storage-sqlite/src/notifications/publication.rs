//! 由提交领域事实的事务发布通知，调用方不能提供通知正文。

use super::{StorageResult, conflict, fingerprint};
use rusqlite::{OptionalExtension, Transaction, params};

pub(crate) fn publish_session_notice(
    tx: &Transaction<'_>,
    event: &str,
    session: &str,
    turn: Option<&str>,
    event_type: &str,
    event_version: i64,
) -> StorageResult<()> {
    let Some(turn) = turn.filter(|_| event_version == 1) else {
        return Ok(());
    };
    let (category, resource, state) = match event_type {
        "ApprovalRequested" => {
            let Some(id) = event.strip_suffix(":ApprovalRequested").filter(|id| {
                id.strip_prefix("approval-turn-").is_some_and(|suffix| {
                    suffix.len() == 32
                        && suffix
                            .bytes()
                            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
                })
            }) else {
                return Ok(());
            };
            ("approval", id, "WaitingApproval")
        }
        "TurnFailed" | "TurnFailedAfterReconciliation" => ("turn_failure", turn, "Failed"),
        "TurnNeedsReconciliation" => ("turn_failure", turn, "Reconcile"),
        _ => return Ok(()),
    };
    let binding: Option<(String, i64)> = tx
        .query_row(
            "SELECT w.owner_id, t.state_version FROM turns t JOIN sessions s USING(session_id)
         JOIN workspaces w USING(workspace_id)
         WHERE t.turn_id=?1 AND t.session_id=?2 AND t.state=?5
           AND (?3<>'approval' OR EXISTS (SELECT 1 FROM approval_requests a
                JOIN http_approval_bindings b USING(approval_id)
                WHERE a.approval_id=?4 AND a.subject_id=w.owner_id AND a.session_id=t.session_id
                  AND a.turn_id=t.turn_id AND b.turn_state_version=t.state_version))",
            params![turn, session, category, resource, state],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    if let Some((owner, version)) = binding {
        insert(tx, event, &owner, category, resource, version)?;
    }
    Ok(())
}

/// 全局事实关联同事务的审计 ID。普通会话清理不会删除已脱敏的全局删除提醒。
pub(crate) fn publish_committed_notice(
    tx: &Transaction<'_>,
    event: &str,
    subject: &str,
    category: &str,
    resource: &str,
    version: i64,
) -> StorageResult<()> {
    if matches!(
        category,
        "plugin_upgrade" | "plugin_rollback" | "plugin_disable"
    ) {
        tx.execute(
            "UPDATE notifications SET state='superseded' WHERE subject_id=?1 AND resource_key=?2
               AND resource_version<?3 AND state='pending'
               AND category IN ('plugin_upgrade','plugin_rollback','plugin_disable','plugin_failure')",
            params![subject, resource, version],
        )?;
    }
    insert(tx, event, subject, category, resource, version)
}

fn insert(
    tx: &Transaction<'_>,
    event: &str,
    owner: &str,
    category: &str,
    resource: &str,
    version: i64,
) -> StorageResult<()> {
    // 事件号和归属固定同一条通知，重放原事实不会再次提醒。
    let id = format!("notice-{}", fingerprint(&[owner, event]));
    if tx.execute(
        "INSERT INTO notifications(notification_id,event_id,subject_id,category,state,created_at,
             resource_version,resource_key)
         VALUES(?1,?2,?3,?4,'pending',strftime('%Y-%m-%dT%H:%M:%fZ','now'),?5,?6)
         ON CONFLICT(notification_id) DO NOTHING",
        params![id, event, owner, category, version, resource],
    )? == 0
    {
        let duplicate: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM notifications WHERE notification_id=?1
                AND event_id=?2 AND subject_id=?3 AND category=?4 AND resource_version=?5 AND resource_key=?6)",
            params![id,event,owner,category,version,resource], |row| row.get(0),
        )?;
        if !duplicate {
            return Err(conflict());
        }
    }
    Ok(())
}
