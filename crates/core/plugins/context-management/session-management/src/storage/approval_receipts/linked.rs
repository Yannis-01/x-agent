//! 调度读取已决审批，并在续跑或结束事务中核对检查点关联。

use super::*;

pub use authorization_and_approval_contracts::LinkedApprovalState;

pub use authorization_and_approval_contracts::ReadyApproval;

pub struct StoredApprovalBinding {
    pub approval_id: String,
    pub subject_id: String,
    pub session_id: String,
    pub turn_id: String,
    pub binding_digest: String,
}

impl StoredApprovalBinding {
    pub fn as_record(&self) -> ApprovalBindingRecord<'_> {
        ApprovalBindingRecord {
            approval_id: &self.approval_id,
            subject_id: &self.subject_id,
            session_id: &self.session_id,
            turn_id: &self.turn_id,
            binding_digest: &self.binding_digest,
        }
    }
}

impl SqliteStore {
    /// 仅读取调度器签发的审批。审批结束后，通过独立回执保留幂等重试。
    pub fn load_runtime_approval_binding(
        &self,
        approval_id: &str,
    ) -> StorageResult<Option<StoredApprovalBinding>> {
        self.with_read_connection(|connection| {
            Ok(connection.query_row(
                "SELECT a.approval_id, a.subject_id, a.session_id, a.turn_id, b.binding_digest
                 FROM approval_requests a JOIN http_approval_bindings b USING(approval_id)
                 WHERE a.approval_id = ?1
                   AND (b.decision_idempotency_key IS NOT NULL OR EXISTS (
                       SELECT 1 FROM checkpoint_approval_links l WHERE l.approval_id = a.approval_id))",
                [approval_id],
                |row| Ok(StoredApprovalBinding {
                    approval_id: row.get(0)?,
                    subject_id: row.get(1)?,
                    session_id: row.get(2)?,
                    turn_id: row.get(3)?,
                    binding_digest: row.get(4)?,
                }),
            ).optional()?)
        })
    }

    /// 调度器只领取已决定或已过期的等待版本。写事务会重新核对所有约束。
    pub fn ready_runtime_approvals(&self) -> StorageResult<Vec<ReadyApproval>> {
        self.with_read_connection(|connection| {
            let mut statement = connection.prepare(
                "SELECT t.turn_id, t.state_version, CASE
                     WHEN a.state = 'Denied' THEN 1 WHEN a.state = 'Cancelled' THEN 2
                     WHEN unixepoch(a.expires_at) <= unixepoch('now') THEN 3 ELSE 0 END
                 FROM turns t
                 JOIN checkpoint_approval_links l ON l.checkpoint_id = t.checkpoint_id
                 JOIN approval_requests a ON a.approval_id = l.approval_id
                 JOIN http_approval_bindings b ON b.approval_id = a.approval_id
                 WHERE t.state = 'WaitingApproval' AND t.state_version = b.turn_state_version
                   AND a.turn_id = t.turn_id AND a.session_id = t.session_id
                   AND a.approval_id GLOB 'approval-turn-*'
                   AND (a.state IN ('Approved', 'Denied', 'Cancelled')
                        OR unixepoch(a.expires_at) <= unixepoch('now'))
                 ORDER BY t.session_id",
            )?;
            let rows = statement.query_map([], |row| {
                let state = match row.get::<_, u8>(2)? {
                    1 => LinkedApprovalState::Denied,
                    2 => LinkedApprovalState::Cancelled,
                    3 => LinkedApprovalState::Expired,
                    _ => LinkedApprovalState::Approved,
                };
                Ok(ReadyApproval {
                    turn_id: row.get(0)?,
                    waiting_version: row.get(1)?,
                    state,
                })
            })?;
            Ok(rows.collect::<Result<Vec<_>, _>>()?)
        })
    }
}

/// 副作用仅在已消费本审批且仍处于同一个 Running 版本时获得执行权。
pub(crate) fn require_consumed_approval_in(
    transaction: &Transaction<'_>,
    binding: &ApprovalBindingRecord<'_>,
    running_version: i64,
    now: u64,
) -> StorageResult<()> {
    let receipt = load_binding(transaction, binding)?;
    let consumed: bool = transaction.query_row(
        "SELECT EXISTS(SELECT 1 FROM turns t JOIN checkpoint_approval_links l
               ON l.checkpoint_id = t.checkpoint_id
          WHERE t.turn_id = ?1 AND t.state = 'Running' AND l.approval_id = ?2)",
        params![binding.turn_id, binding.approval_id],
        |row| row.get(0),
    )?;
    if !consumed
        || receipt.version.checked_add(1) != Some(running_version)
        || active_turn_version(transaction, binding)? != running_version
        || is_expired(transaction, receipt.expires_at, now)?
    {
        return Err(StorageError::TurnConflict);
    }
    require_decision(transaction, binding, &receipt, "Approved", "approved")
}

/// 重启只核对原调用开始时已获批准的事实，当前时间不会使历史证明过期。
pub(crate) fn require_historical_artifact_approval_in(
    transaction: &Transaction<'_>,
    invocation_id: &str,
) -> StorageResult<()> {
    let (approval, owner, session, turn, digest): (String, String, String, String, String) =
        transaction
            .query_row(
                "SELECT r.approval_id, r.subject_id, r.session_id, r.turn_id, b.binding_digest
             FROM invocations i JOIN turns t
                ON t.turn_id = i.turn_id AND t.active_invocation_id = i.invocation_id
             JOIN checkpoint_approval_links l ON l.checkpoint_id = t.checkpoint_id
             JOIN approval_requests r ON r.approval_id = l.approval_id
                AND r.approval_id = i.idempotency_key AND r.session_id = t.session_id
                AND r.turn_id = i.turn_id AND r.plugin_id = i.plugin_id
                AND r.parameter_digest = i.request_digest
             JOIN http_approval_bindings b USING(approval_id)
             WHERE i.invocation_id = ?1 AND t.state = 'Reconcile'
                AND b.turn_state_version = t.state_version - 2
                AND julianday(r.responded_at) <= julianday(i.started_at)
                AND julianday(i.started_at) < julianday(r.expires_at)",
                [invocation_id],
                |row| {
                    Ok((
                        row.get(0)?,
                        row.get(1)?,
                        row.get(2)?,
                        row.get(3)?,
                        row.get(4)?,
                    ))
                },
            )
            .optional()?
            .ok_or(StorageError::TurnConflict)?;
    let binding = ApprovalBindingRecord {
        approval_id: &approval,
        subject_id: &owner,
        session_id: &session,
        turn_id: &turn,
        binding_digest: &digest,
    };
    let receipt = load_binding(transaction, &binding)?;
    require_decision(transaction, &binding, &receipt, "Approved", "approved")
}

pub(crate) fn require_linked_disposition(
    transaction: &Transaction<'_>,
    binding: &ApprovalBindingRecord<'_>,
    waiting_version: i64,
    disposition: LinkedApprovalState,
) -> StorageResult<()> {
    let receipt = load_binding(transaction, binding)?;
    if receipt.version != waiting_version
        || active_turn_version(transaction, binding)? != waiting_version
    {
        return Err(StorageError::TurnConflict);
    }
    match disposition {
        LinkedApprovalState::Denied => {
            require_decision(transaction, binding, &receipt, "Denied", "denied")
        }
        LinkedApprovalState::Cancelled => {
            require_decision(transaction, binding, &receipt, "Cancelled", "cancelled")
        }
        // 过期观察可能早于当前事务。已提交的拒绝或取消必须走对应的终止路径。
        LinkedApprovalState::Expired
            if matches!(receipt.state.as_str(), "Pending" | "Approved")
                && is_expired(transaction, receipt.expires_at, 0)? =>
        {
            Ok(())
        }
        _ => Err(StorageError::TurnConflict),
    }
}

/// 已提交的拒绝或取消优先于晚到的通用时限观察。
pub(crate) fn has_committed_negative_in(
    transaction: &Transaction<'_>,
    record: &crate::storage::StoredApprovalCheckpoint,
) -> StorageResult<bool> {
    Ok(transaction.query_row(
        "SELECT EXISTS(
           SELECT 1 FROM checkpoint_approval_links l
           JOIN approval_requests r USING(approval_id)
           JOIN http_approval_bindings b USING(approval_id)
           JOIN audit_records a USING(approval_id)
           WHERE l.checkpoint_id = ?1 AND b.turn_state_version = ?2
             AND r.approval_id GLOB 'approval-turn-*'
             AND r.turn_id = ?3 AND r.session_id = ?4 AND r.subject_id = ?5
             AND ((r.state = 'Denied' AND r.decision = 'denied')
               OR (r.state = 'Cancelled' AND r.decision = 'cancelled'))
             AND b.decision_idempotency_key IS NOT NULL
             AND a.audit_id = 'approval-audit:' || r.approval_id
             AND a.subject_id = r.subject_id AND a.session_id = r.session_id
             AND a.turn_id = r.turn_id AND a.action = 'approval.respond'
             AND a.decision = r.decision AND a.details_digest = b.decision_digest
       )",
        params![
            record.checkpoint_id,
            record.waiting_version,
            record.turn_id,
            record.session_id,
            record.owner_id,
        ],
        |row| row.get(0),
    )?)
}
