//! 会话所有者只读取当前待审批的脱敏摘要，并通过同一事务提交决定。

use super::*;
use serde::Deserialize;

pub use authorization_and_approval_contracts::PendingRuntimeApproval as StoredPendingApproval;

#[derive(Deserialize)]
struct Overview {
    approval_id: String,
    turn_state_version: i64,
    expires_at: u64,
    plugin_id: String,
    plugin_version: String,
    capability: String,
    action: String,
    risk: String,
    permissions: Vec<String>,
    parameter_digest: String,
}

impl SqliteStore {
    pub fn load_owned_pending_runtime_approval(
        &self,
        session_id: &str,
        owner: &str,
    ) -> StorageResult<Option<StoredPendingApproval>> {
        self.with_read_transaction(|transaction| {
            let visible: bool = transaction.query_row(
                "SELECT EXISTS(SELECT 1 FROM sessions s JOIN workspaces w USING(workspace_id)
                    WHERE s.session_id=?1 AND w.owner_id=?2)",
                params![session_id, owner],
                |row| row.get(0),
            )?;
            if !visible {
                return Err(StorageError::NotFound("session".into()));
            }
            let mut query = transaction.prepare(
                "SELECT a.approval_id, t.turn_id, t.state_version, unixepoch(a.expires_at),
                        a.plugin_id, a.risk_level, a.parameter_digest, e.payload_json, e.payload_digest
                 FROM turns t
                 JOIN sessions s ON s.session_id=t.session_id AND s.state IN ('Active','Idle')
                 JOIN checkpoint_approval_links l ON l.checkpoint_id=t.checkpoint_id
                 JOIN approval_requests a ON a.approval_id=l.approval_id
                 JOIN http_approval_bindings b ON b.approval_id=a.approval_id
                 LEFT JOIN events e ON e.event_id=a.approval_id || ':ApprovalRequested'
                     AND e.session_id=t.session_id AND e.turn_id=t.turn_id
                     AND e.event_type='ApprovalRequested' AND e.event_version=1
                 WHERE t.session_id=?1 AND a.subject_id=?2 AND a.session_id=t.session_id
                   AND a.turn_id=t.turn_id AND t.state='WaitingApproval' AND a.state='Pending'
                   AND t.state_version=b.turn_state_version AND b.decision_idempotency_key IS NULL
                   AND unixepoch(a.expires_at)>unixepoch('now') AND a.approval_id GLOB 'approval-turn-*'
                 LIMIT 2",
            )?;
            let mut rows = query.query(params![session_id, owner])?;
            let Some(row) = rows.next()? else {
                return Ok(None);
            };
            let pending = read_pending(row, session_id)?;
            if rows.next()?.is_some() {
                return Err(inconsistent());
            }
            Ok(Some(pending))
        })
    }
}

fn read_pending(row: &rusqlite::Row<'_>, session_id: &str) -> StorageResult<StoredPendingApproval> {
    let approval_id: String = row.get(0)?;
    let turn_id: String = row.get(1)?;
    let turn_state_version = row.get(2)?;
    let expires_at = row.get(3)?;
    let plugin_id: String = row.get(4)?;
    let risk: String = row.get(5)?;
    let parameter_digest: String = row.get(6)?;
    let payload: String = row.get::<_, Option<_>>(7)?.ok_or_else(inconsistent)?;
    let digest: String = row.get(8)?;
    if payload.len() > 8192 || format!("{:x}", Sha256::digest(payload.as_bytes())) != digest {
        return Err(inconsistent());
    }
    // 只提取公开展示字段，并与审批主记录核对，原始工具参数不会随此接口返回。
    let overview: Overview = serde_json::from_str(&payload).map_err(|_| inconsistent())?;
    if overview.approval_id != approval_id
        || overview.turn_state_version != turn_state_version
        || overview.expires_at != expires_at
        || overview.plugin_id != plugin_id
        || overview.risk != risk
        || overview.parameter_digest != parameter_digest
        || !matches!(risk.as_str(), "high" | "critical")
    {
        return Err(inconsistent());
    }
    Ok(StoredPendingApproval {
        approval_id,
        session_id: session_id.into(),
        turn_id,
        turn_state_version,
        expires_at,
        plugin_id,
        plugin_version: overview.plugin_version,
        capability: overview.capability,
        action: overview.action,
        risk,
        permissions: overview.permissions,
        parameter_digest,
    })
}

pub(super) fn require_pending_device(
    transaction: &Transaction<'_>,
    binding: &ApprovalBindingRecord<'_>,
    device_id: &str,
) -> StorageResult<()> {
    let owner_device: bool = transaction.query_row(
        "SELECT EXISTS(SELECT 1 FROM devices WHERE device_id=?1 AND owner_id=?2 AND revoked_at IS NULL)",
        params![device_id, binding.subject_id],
        |row| row.get(0),
    )?;
    if !owner_device {
        return Err(StorageError::NotFound("approval".into()));
    }
    let waiting: bool = transaction.query_row(
        "SELECT EXISTS(SELECT 1 FROM turns t
            JOIN checkpoint_approval_links l ON l.checkpoint_id=t.checkpoint_id
            WHERE t.turn_id=?1 AND t.session_id=?2 AND t.state='WaitingApproval' AND l.approval_id=?3)",
        params![binding.turn_id, binding.session_id, binding.approval_id],
        |row| row.get(0),
    )?;
    if !waiting {
        return Err(StorageError::TurnConflict);
    }
    Ok(())
}

fn inconsistent() -> StorageError {
    StorageError::Recovery("runtime approval overview does not match its waiting version".into())
}
