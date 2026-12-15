//! 显式重新申请过期审批。旧审批决定只用于审计和幂等回执。

use super::*;
use crate::storage::turn_state::ensure_execution_slot;
use rusqlite::{Connection, Row};

mod candidates;
pub use candidates::{ApprovalRenewalCandidate, ApprovalRenewalPage};

pub use authorization_and_approval_contracts::{ApprovalRenewalCommand, ApprovalRenewalReceipt};

/// 存储错误到续期结果契约的分类。HTTP 语义由审批插件按契约变体映射。
impl From<StorageError> for authorization_and_approval_contracts::RuntimeApprovalStoreError {
    fn from(error: StorageError) -> Self {
        match error {
            StorageError::NotFound(_) => Self::NotFound,
            StorageError::TurnConflict => Self::StateConflict,
            StorageError::DuplicateIdempotency => Self::IdempotencyConflict,
            StorageError::SessionRecoveryRequired => Self::SessionRecoveryRequired,
            StorageError::WriteContention => Self::WriteContention,
            _ => Self::Unavailable,
        }
    }
}

impl SqliteStore {
    /// 相同命令重试返回原结果，即使新审批已进入后续状态。
    pub fn replay_approval_renewal(
        &self,
        command: &ApprovalRenewalCommand<'_>,
    ) -> StorageResult<Option<ApprovalRenewalReceipt>> {
        self.with_read_connection(|connection| {
            let row = connection
                .query_row(
                    "SELECT r.new_approval_id, a.turn_id, r.waiting_version,
                        r.request_id = ?2 AND r.idempotency_key = ?3 AND r.suspended_version = ?4
                 FROM approval_renewal_receipts r
                 JOIN approval_requests a ON a.approval_id = r.previous_approval_id
                 WHERE r.previous_approval_id = ?1",
                    params![
                        command.previous_approval_id,
                        command.request_id,
                        command.idempotency_key,
                        command.suspended_version
                    ],
                    |row| {
                        Ok((
                            ApprovalRenewalReceipt {
                                approval_id: row.get(0)?,
                                turn_id: row.get(1)?,
                                turn_state_version: row.get(2)?,
                            },
                            row.get::<_, bool>(3)?,
                        ))
                    },
                )
                .optional()?;
            match row {
                Some((receipt, true)) => Ok(Some(receipt)),
                Some((_, false)) => Err(StorageError::DuplicateIdempotency),
                None => Ok(None),
            }
        })
    }

    /// 只有确实由审批过期暂停且尚未派发的版本可重新签发。
    pub fn load_renewable_approval_checkpoint(
        &self,
        command: &ApprovalRenewalCommand<'_>,
    ) -> StorageResult<Option<StoredApprovalCheckpoint>> {
        self.with_read_connection(|connection| renewable(connection, command))
    }

    /// 单事务替换检查点与待审批请求。全程不进入 Running，不重放模型或工具步骤。
    pub fn replace_expired_approval_checkpoint(
        &self,
        command: &ApprovalRenewalCommand<'_>,
        change: TurnWrite<'_>,
        previous: &StoredApprovalCheckpoint,
        sealed_json: &str,
        approval: NewApprovalRequest<'_>,
    ) -> StorageResult<()> {
        let binding = &approval.binding;
        if !matches_edge(change, "Suspended", "WaitingApproval")
            || change.before.version != command.suspended_version
            || change.turn_id != previous.turn_id
            || change.session_id != previous.session_id
            || binding.turn_id != previous.turn_id
            || binding.session_id != previous.session_id
            || binding.subject_id != previous.owner_id
            || binding.approval_id == command.previous_approval_id
            || sealed_json.is_empty()
            || sealed_json.len() > MAX_CHECKPOINT_BYTES
        {
            return Err(StorageError::TurnConflict);
        }
        self.with_durable_immediate_write_transaction(|transaction| {
            if renewable(transaction, command)?.as_ref() != Some(previous) {
                return Err(StorageError::TurnConflict);
            }
            let binding_unchanged: bool = transaction.query_row(
                "SELECT EXISTS(SELECT 1 FROM approval_requests a
                   JOIN http_approval_bindings b USING(approval_id)
                   WHERE a.approval_id = ?1 AND b.binding_digest = ?2
                     AND a.plugin_id = ?3 AND a.parameter_digest = ?4
                     AND a.risk_level = ?5 AND a.policy_version = ?6)",
                params![command.previous_approval_id, binding.binding_digest, approval.plugin_id,
                    approval.parameter_digest, approval.risk, approval.policy_version],
                |row| row.get(0),
            )?;
            if !binding_unchanged {
                return Err(StorageError::TurnConflict);
            }
            ensure_execution_slot(transaction, change.session_id, change.turn_id)?;
            let checkpoint_id = approval_checkpoint_id(change.turn_id, change.after.version);
            if transaction.execute(
                "INSERT INTO checkpoints(checkpoint_id, turn_id, step, checkpoint_json, plugin_versions_json, created_at)
                 SELECT ?1, turn_id, step, ?2, plugin_versions_json, CURRENT_TIMESTAMP
                 FROM checkpoints WHERE checkpoint_id = ?3",
                params![checkpoint_id, sealed_json, previous.checkpoint_id],
            )? != 1 {
                return Err(StorageError::TurnConflict);
            }
            write_transition(transaction, change, "TurnWaitingApproval")?;
            if transaction.execute(
                "UPDATE turns SET checkpoint_id = ?2 WHERE turn_id = ?1 AND checkpoint_id = ?3",
                params![change.turn_id, checkpoint_id, previous.checkpoint_id],
            )? != 1 || transaction.execute(
                "DELETE FROM checkpoints WHERE checkpoint_id = ?1 AND turn_id = ?2",
                params![previous.checkpoint_id, change.turn_id],
            )? != 1 {
                return Err(StorageError::TurnConflict);
            }
            record_pending_in(transaction, &approval)?;
            transaction.execute(
                "INSERT INTO checkpoint_approval_links(checkpoint_id, approval_id) VALUES (?1, ?2)",
                params![checkpoint_id, binding.approval_id],
            )?;
            transaction.execute(
                "INSERT INTO approval_renewal_receipts(
                    previous_approval_id, new_approval_id, request_id, idempotency_key, suspended_version, waiting_version
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![command.previous_approval_id, binding.approval_id, command.request_id,
                    command.idempotency_key, command.suspended_version, change.after.version],
            )?;
            Ok(())
        })
    }
}

fn renewable(
    connection: &Connection,
    command: &ApprovalRenewalCommand<'_>,
) -> StorageResult<Option<StoredApprovalCheckpoint>> {
    Ok(connection
        .query_row(
            &format!(
                "SELECT {CHECKPOINT_COLUMNS} {RENEWABLE_ROWS}
           AND a.approval_id = ?1 AND t.state_version = ?2
           AND length(CAST(c.checkpoint_json AS BLOB)) <= ?3"
            ),
            params![
                command.previous_approval_id,
                command.suspended_version,
                MAX_CHECKPOINT_BYTES
            ],
            read_checkpoint,
        )
        .optional()?)
}

const CHECKPOINT_COLUMNS: &str = "c.checkpoint_id, t.turn_id, t.session_id, s.workspace_id,
    w.owner_id, h.turn_state_version, c.checkpoint_json";

const RENEWABLE_ROWS: &str = "FROM turns t
         JOIN checkpoints c ON c.checkpoint_id = t.checkpoint_id AND c.turn_id = t.turn_id
             AND c.plugin_versions_json = t.plugin_versions_json
         JOIN sessions s ON s.session_id = t.session_id
         JOIN workspaces w ON w.workspace_id = s.workspace_id
         JOIN checkpoint_approval_links l ON l.checkpoint_id = c.checkpoint_id
         JOIN approval_requests a ON a.approval_id = l.approval_id
         JOIN http_approval_bindings h ON h.approval_id = a.approval_id
         JOIN events e ON e.event_id = t.turn_id || ':state:' || t.state_version
             AND e.session_id = t.session_id AND e.turn_id = t.turn_id AND e.event_type = 'TurnApprovalExpired'
         WHERE t.state = 'Suspended' AND s.state IN ('Active', 'Idle')
           AND t.state_version = h.turn_state_version + 1 AND t.active_invocation_id IS NULL
           AND t.state_version <= 9223372036854775805
           AND a.turn_id = t.turn_id AND a.session_id = t.session_id AND a.subject_id = w.owner_id
           AND a.state IN ('Pending', 'Approved') AND unixepoch(a.expires_at) <= unixepoch('now')
           AND NOT EXISTS(SELECT 1 FROM turns active WHERE active.session_id = t.session_id
                          AND active.turn_id != t.turn_id
                          AND active.state IN ('Running', 'Committing', 'WaitingApproval',
                                               'Suspended', 'Recovering', 'Reconcile'))
           AND NOT EXISTS(SELECT 1 FROM approval_renewal_receipts r
                          WHERE r.previous_approval_id = a.approval_id)";

fn read_checkpoint(row: &Row<'_>) -> rusqlite::Result<StoredApprovalCheckpoint> {
    Ok(StoredApprovalCheckpoint {
        checkpoint_id: row.get(0)?,
        turn_id: row.get(1)?,
        session_id: row.get(2)?,
        workspace_id: row.get(3)?,
        owner_id: row.get(4)?,
        waiting_version: row.get(5)?,
        sealed_json: row.get(6)?,
    })
}
