//! 已认证审批的绑定、决定和审计事务；在途 Ask 复用同一表与回执。

use crate::storage::{SqliteStore, StorageError, StorageResult, events::append_event_to};
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

mod inflight;
mod linked;
mod owner;
mod runtime_store;
pub use linked::{LinkedApprovalState, ReadyApproval, StoredApprovalBinding};
pub(crate) use linked::{
    has_committed_negative_in, require_consumed_approval_in,
    require_historical_artifact_approval_in, require_linked_disposition,
};
pub use owner::StoredPendingApproval;

pub use authorization_and_approval_contracts::{
    ApprovalBindingRecord, ApprovalOverview, NewApprovalRequest,
};

#[derive(Clone, Copy)]
pub struct ApprovalDecisionRecord<'a> {
    pub binding: ApprovalBindingRecord<'a>,
    pub request_id: &'a str,
    pub idempotency_key: &'a str,
    pub decision_digest: &'a str,
    pub decision: &'a str,
    pub turn_state_version: i64,
    pub now: u64,
}

struct ReceiptBinding {
    version: i64,
    expires_at: u64,
    state: String,
    idempotency_key: Option<String>,
    decision_digest: Option<String>,
}

impl SqliteStore {
    /// 将待审批记录绑定到当时的 Turn 版本，记录与会话事实一起提交。
    pub fn record_http_approval(&self, request: NewApprovalRequest<'_>) -> StorageResult<()> {
        self.with_transaction(|transaction| record_pending_in(transaction, &request))
    }

    /// 已提交回执可原样重放。读取回执不会恢复运行时授权。
    pub fn replay_http_approval(
        &self,
        decision: &ApprovalDecisionRecord<'_>,
    ) -> StorageResult<bool> {
        self.with_connection(|connection| {
            let receipt = load_binding(connection, &decision.binding)?;
            if receipt.version != decision.turn_state_version {
                return Err(StorageError::TurnConflict);
            }
            let Some(key) = receipt.idempotency_key else {
                return Ok(false);
            };
            if key == decision.idempotency_key
                && receipt.decision_digest.as_deref() == Some(decision.decision_digest)
            {
                Ok(true)
            } else {
                Err(StorageError::DuplicateIdempotency)
            }
        })
    }

    /// 决定、幂等回执、会话事实和审计记录在同一个事务内发布。
    pub fn commit_http_approval(&self, decision: ApprovalDecisionRecord<'_>) -> StorageResult<()> {
        self.commit_http_approval_with_device(decision, None)
    }

    /// 普通设备只能处理自身会话当前等待的运行时审批。
    pub fn commit_owned_runtime_approval(
        &self,
        decision: ApprovalDecisionRecord<'_>,
        device_id: &str,
    ) -> StorageResult<()> {
        self.commit_http_approval_with_device(decision, Some(device_id))
    }

    fn commit_http_approval_with_device(
        &self,
        decision: ApprovalDecisionRecord<'_>,
        device_id: Option<&str>,
    ) -> StorageResult<()> {
        self.with_immediate_write_transaction(|transaction| {
            let binding = &decision.binding;
            let receipt = load_binding(transaction, binding)?;
            if let Some(device_id) = device_id {
                owner::require_pending_device(transaction, binding, device_id)?;
            }
            if receipt.state != "Pending"
                || receipt.idempotency_key.is_some()
                || receipt.version != decision.turn_state_version
                || receipt.version != active_turn_version(transaction, binding)?
                || is_expired(transaction, receipt.expires_at, decision.now)?
            {
                return Err(StorageError::TurnConflict);
            }
            let state = match decision.decision {
                "approved" => "Approved",
                "denied" => "Denied",
                "cancelled" => "Cancelled",
                _ => return Err(StorageError::TurnConflict),
            };
            let now = timestamp(transaction)?;
            transaction.execute(
                "UPDATE approval_requests SET state = ?2, decision = ?3, responded_by = ?4, responded_at = ?5
                 WHERE approval_id = ?1",
                params![binding.approval_id, state, decision.decision, binding.subject_id, now],
            )?;
            transaction.execute(
                "UPDATE http_approval_bindings SET decision_idempotency_key = ?2, decision_digest = ?3
                 WHERE approval_id = ?1",
                params![binding.approval_id, decision.idempotency_key, decision.decision_digest],
            )?;
            transaction.execute(
                "INSERT INTO audit_records(audit_id, occurred_at, trace_id, request_id, subject_id,
                   session_id, turn_id, action, resource, decision, approval_id, details_digest, device_id, retention_until)
                 VALUES (?1, ?2, ?3, ?3, ?4, ?5, ?6, 'approval.respond', ?7, ?8, ?7, ?9,
                   ?10,
                   strftime('%Y-%m-%dT%H:%M:%fZ', ?2, '+90 days'))",
                params![
                    format!("approval-audit:{}", binding.approval_id), now, decision.request_id,
                    binding.subject_id, binding.session_id, binding.turn_id, binding.approval_id,
                    decision.decision, decision.decision_digest, device_id,
                ],
            )?;
            fact(transaction, binding, "ApprovalResolved", json!({
                "approval_id": binding.approval_id,
                "turn_state_version": receipt.version,
                "decision": decision.decision,
            }), &now)
        })
    }

    /// 授权查询也检查持久绑定，避免复用已推进的 Turn 或过期的审批。
    pub fn verify_http_approval(
        &self,
        binding: &ApprovalBindingRecord<'_>,
        now: u64,
        affirming: bool,
    ) -> StorageResult<()> {
        self.with_transaction(|transaction| {
            let record = load_binding(transaction, binding)?;
            if is_expired(transaction, record.expires_at, now)?
                || record.version != active_turn_version(transaction, binding)?
                || affirming
                    && (record.state != "Approved"
                        || record.idempotency_key.is_none()
                        || record.decision_digest.is_none())
            {
                return Err(StorageError::TurnConflict);
            }
            Ok(())
        })
    }
}

pub(super) fn record_pending_in(
    transaction: &Transaction<'_>,
    request: &NewApprovalRequest<'_>,
) -> StorageResult<()> {
    let binding = &request.binding;
    let version = active_turn_version(transaction, binding)?;
    if binding.approval_id.trim().is_empty()
        || binding.binding_digest.trim().is_empty()
        || is_expired(transaction, request.expires_at, 0)?
    {
        return Err(StorageError::TurnConflict);
    }
    let now = timestamp(transaction)?;
    transaction.execute(
        "INSERT INTO approval_requests(approval_id, subject_id, session_id, turn_id, plugin_id,
           parameter_digest, risk_level, policy_version, state, expires_at, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 'Pending',
           strftime('%Y-%m-%dT%H:%M:%SZ', ?9, 'unixepoch'), ?10)",
        params![
            binding.approval_id,
            binding.subject_id,
            binding.session_id,
            binding.turn_id,
            request.plugin_id,
            request.parameter_digest,
            request.risk,
            request.policy_version,
            request.expires_at,
            now,
        ],
    )?;
    transaction.execute(
        "INSERT INTO http_approval_bindings(approval_id, turn_state_version, binding_digest)
         VALUES (?1, ?2, ?3)",
        params![binding.approval_id, version, binding.binding_digest],
    )?;
    let mut payload = json!({
        "approval_id": binding.approval_id,
        "turn_state_version": version,
        "expires_at": request.expires_at,
    });
    if let Some(overview) = &request.overview {
        payload["plugin_id"] = json!(request.plugin_id);
        payload["plugin_version"] = json!(overview.plugin_version);
        payload["capability"] = json!(overview.capability);
        payload["action"] = json!(overview.action);
        payload["risk"] = json!(request.risk);
        payload["permissions"] = json!(overview.permissions);
        payload["parameter_digest"] = json!(request.parameter_digest);
    }
    fact(transaction, binding, "ApprovalRequested", payload, &now)
}

/// 在续跑事务内校验原版本的有效批准和对应审计。
pub(super) fn require_approved_in(
    transaction: &Transaction<'_>,
    binding: &ApprovalBindingRecord<'_>,
    waiting_version: i64,
    now: u64,
) -> StorageResult<()> {
    let receipt = load_binding(transaction, binding)?;
    if receipt.version != waiting_version
        || receipt.version != active_turn_version(transaction, binding)?
        || is_expired(transaction, receipt.expires_at, now)?
    {
        return Err(StorageError::TurnConflict);
    }
    require_decision(transaction, binding, &receipt, "Approved", "approved")
}

fn require_decision(
    transaction: &Transaction<'_>,
    binding: &ApprovalBindingRecord<'_>,
    receipt: &ReceiptBinding,
    state: &str,
    decision: &str,
) -> StorageResult<()> {
    let Some(digest) = receipt.decision_digest.as_ref() else {
        return Err(StorageError::TurnConflict);
    };
    if receipt.state != state || receipt.idempotency_key.is_none() {
        return Err(StorageError::TurnConflict);
    }
    let committed: bool = transaction.query_row(
        "SELECT EXISTS (
           SELECT 1 FROM audit_records a JOIN approval_requests r USING(approval_id)
           WHERE r.approval_id = ?1 AND r.decision = ?3
             AND a.audit_id = 'approval-audit:' || r.approval_id
             AND a.subject_id = r.subject_id AND a.session_id = r.session_id AND a.turn_id = r.turn_id
             AND a.action = 'approval.respond' AND a.decision = ?3 AND a.details_digest = ?2
         )",
        params![binding.approval_id, digest, decision],
        |row| row.get(0),
    )?;
    if !committed {
        return Err(StorageError::TurnConflict);
    }
    Ok(())
}

fn active_turn_version(
    connection: &Connection,
    binding: &ApprovalBindingRecord<'_>,
) -> StorageResult<i64> {
    connection
        .query_row(
            "SELECT t.state_version FROM turns t JOIN sessions s USING(session_id)
         JOIN workspaces w USING(workspace_id)
         WHERE t.turn_id = ?1 AND t.session_id = ?2 AND w.owner_id = ?3
           AND t.state IN ('Running', 'WaitingApproval') AND s.state IN ('Active', 'Idle')",
            params![binding.turn_id, binding.session_id, binding.subject_id],
            |row| row.get(0),
        )
        .optional()?
        .ok_or(StorageError::TurnConflict)
}

fn load_binding(
    connection: &Connection,
    binding: &ApprovalBindingRecord<'_>,
) -> StorageResult<ReceiptBinding> {
    let (digest, record) = connection
        .query_row(
            "SELECT b.binding_digest, b.turn_state_version, unixepoch(a.expires_at), a.state,
            b.decision_idempotency_key, b.decision_digest
         FROM approval_requests a JOIN http_approval_bindings b USING(approval_id)
         JOIN sessions s ON s.session_id = a.session_id JOIN workspaces w USING(workspace_id)
         WHERE a.approval_id = ?1 AND a.subject_id = ?2 AND a.session_id = ?3 AND a.turn_id = ?4
           AND w.owner_id = a.subject_id",
            params![
                binding.approval_id,
                binding.subject_id,
                binding.session_id,
                binding.turn_id
            ],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    ReceiptBinding {
                        version: row.get(1)?,
                        expires_at: row.get(2)?,
                        state: row.get(3)?,
                        idempotency_key: row.get(4)?,
                        decision_digest: row.get(5)?,
                    },
                ))
            },
        )
        .optional()?
        .ok_or_else(|| StorageError::NotFound("approval".into()))?;
    if digest != binding.binding_digest {
        return Err(StorageError::TurnConflict);
    }
    Ok(record)
}

fn timestamp(transaction: &Transaction<'_>) -> StorageResult<String> {
    Ok(
        transaction.query_row("SELECT strftime('%Y-%m-%dT%H:%M:%fZ', 'now')", [], |row| {
            row.get(0)
        })?,
    )
}

fn is_expired(
    transaction: &Transaction<'_>,
    expires_at: u64,
    requested_at: u64,
) -> StorageResult<bool> {
    // 进入 SQLite 事务前也可能等待连接锁。提交使用服务器和事务时钟的较晚时间。
    let transaction_now: u64 =
        transaction.query_row("SELECT unixepoch('now')", [], |row| row.get(0))?;
    Ok(requested_at.max(transaction_now) >= expires_at)
}

fn fact(
    transaction: &Transaction<'_>,
    binding: &ApprovalBindingRecord<'_>,
    kind: &str,
    payload: Value,
    now: &str,
) -> StorageResult<()> {
    let payload = payload.to_string();
    let digest = format!("{:x}", Sha256::digest(payload.as_bytes()));
    append_event_to(
        transaction,
        &format!("{}:{kind}", binding.approval_id),
        binding.session_id,
        Some(binding.turn_id),
        kind,
        1,
        Some(&payload),
        &digest,
        None,
        now,
    )?;
    Ok(())
}
