//! Scoped in-flight Ask data in the existing approval transaction and tables.
use super::*;
use authorization_and_approval_contracts::{InflightApprovalQuery, InflightApprovalSnapshot, InflightApprovalState};

fn running_version(
    tx: &Transaction<'_>,
    binding: &ApprovalBindingRecord<'_>,
    workspace: &str,
) -> StorageResult<i64> {
    super::super::turn_state::ensure_execution_slot(tx, binding.session_id, binding.turn_id)?;
    if !binding.approval_id.starts_with("tool-ask-") || workspace.is_empty() {
        return Err(StorageError::TurnConflict);
    }
    tx.query_row(
        "SELECT t.state_version FROM turns t JOIN sessions s USING(session_id)
         JOIN workspaces w USING(workspace_id)
         WHERE t.turn_id=?1 AND t.session_id=?2 AND s.workspace_id=?3 AND w.owner_id=?4
           AND t.state='Running' AND s.state IN ('Active','Idle')
           AND 1=(SELECT COUNT(*) FROM turn_queue_links l JOIN queue_entries q USING(queue_entry_id)
             WHERE l.turn_id=t.turn_id AND q.session_id=t.session_id AND q.state='Running')",
        params![
            binding.turn_id,
            binding.session_id,
            workspace,
            binding.subject_id
        ],
        |row| row.get(0),
    )
    .optional()?
    .ok_or(StorageError::TurnConflict)
}

impl SqliteStore {
    pub(super) fn create_inflight(
        &self,
        workspace: &str,
        request: NewApprovalRequest<'_>,
    ) -> StorageResult<InflightApprovalSnapshot> {
        self.with_immediate_write_transaction(|tx| {
            let version = running_version(tx, &request.binding, workspace)?;
            record_pending_in(tx, &request)?;
            Ok(InflightApprovalSnapshot {
                turn_state_version: version,
                expires_at: request.expires_at,
                state: InflightApprovalState::Pending,
            })
        })
    }

    pub(super) fn inspect_inflight(
        &self,
        query: InflightApprovalQuery<'_>,
    ) -> StorageResult<InflightApprovalSnapshot> {
        self.with_read_transaction(|tx| {
            let record = load_binding(tx, &query.binding)?;
            if record.version != query.turn_state_version
                || record.version != running_version(tx, &query.binding, query.workspace_id)?
                || record.expires_at != query.expires_at
            {
                return Err(StorageError::TurnConflict);
            }
            let state = match record.state.as_str() {
                "Pending"
                    if record.idempotency_key.is_none() && record.decision_digest.is_none() =>
                {
                    // Pending is an undecided row. A partial/corrupt decision
                    // must not be concealed by an otherwise empty receipt.
                    let has_decision: bool = tx.query_row(
                        "SELECT decision IS NOT NULL FROM approval_requests WHERE approval_id=?1",
                        [query.binding.approval_id],
                        |row| row.get(0),
                    )?;
                    if has_decision {
                        return Err(StorageError::TurnConflict);
                    }
                    InflightApprovalState::Pending
                }
                "Approved" => {
                    require_decision(tx, &query.binding, &record, "Approved", "approved")?;
                    InflightApprovalState::Approved
                }
                "Denied" => {
                    require_decision(tx, &query.binding, &record, "Denied", "denied")?;
                    InflightApprovalState::Denied
                }
                "Cancelled" => {
                    require_decision(tx, &query.binding, &record, "Cancelled", "cancelled")?;
                    InflightApprovalState::Cancelled
                }
                _ => return Err(StorageError::TurnConflict),
            };
            Ok(InflightApprovalSnapshot {
                turn_state_version: record.version,
                expires_at: record.expires_at,
                state: if is_expired(tx, record.expires_at, query.now)? {
                    InflightApprovalState::Expired
                } else {
                    state
                },
            })
        })
    }
}
