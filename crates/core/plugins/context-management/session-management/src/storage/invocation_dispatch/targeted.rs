//! 精确绑定外部副作用的包标识，完成只接受宿主托管产物证明。

use super::*;
use crate::storage::attachment_gc::is_file_digest;

pub use agent_runtime_contracts::ExternalInvocationTarget;

impl SqliteStore {
    pub fn record_authorized_targeted_external_invocation(
        &self,
        intent: ExternalInvocationIntent<'_>,
        approval: &ApprovalBindingRecord<'_>,
        now: u64,
        target: ExternalInvocationTarget<'_>,
    ) -> StorageResult<InvocationAdmission> {
        self.record_authorized_external_with(intent, approval, now, Some(target))
    }

    pub fn confirmed_targeted_external_result(
        &self,
        intent: ExternalInvocationIntent<'_>,
        target: ExternalInvocationTarget<'_>,
    ) -> StorageResult<Option<String>> {
        self.confirmed_external_result_with(intent, Some(target))
    }

    /// 应用已独立验证宿主托管产物，账本再次核对产物身份和原请求摘要的绑定。
    pub fn record_confirmed_targeted_invocation(
        &self,
        intent: ExternalInvocationIntent<'_>,
        target: ExternalInvocationTarget<'_>,
        result_reference: &str,
    ) -> StorageResult<InvocationAdmission> {
        if !matches_artifact(
            intent.invocation_id,
            intent.request_digest,
            result_reference,
        ) {
            return Err(StorageError::TurnConflict);
        }
        self.record_confirmed_with(intent, Some(target), result_reference)
    }
}

pub(super) fn insert(
    tx: &Transaction<'_>,
    intent: &ExternalInvocationIntent<'_>,
    target: ExternalInvocationTarget<'_>,
) -> StorageResult<()> {
    if !is_file_digest(intent.invocation_id)
        || !is_file_digest(target.package_digest)
        || ![target.capability, target.action]
            .into_iter()
            .all(|field| field.len() <= 128 && valid_field(field))
    {
        return Err(StorageError::TurnConflict);
    }
    tx.execute(
        "INSERT INTO external_invocation_targets(invocation_id, package_digest, capability, action)
         VALUES (?1, ?2, ?3, ?4)",
        params![
            intent.invocation_id,
            target.package_digest,
            target.capability,
            target.action
        ],
    )?;
    Ok(())
}

/// 复核已消费审批中的完整包和可审查动作，防止首次落账时传错目标。
pub(super) fn require_approved_target(
    tx: &Transaction<'_>,
    intent: &ExternalInvocationIntent<'_>,
    target: ExternalInvocationTarget<'_>,
) -> StorageResult<()> {
    check_approved_target(
        tx,
        ApprovedTarget {
            approval_id: intent.idempotency_key,
            invocation_id: intent.invocation_id,
            session_id: intent.session_id,
            turn_id: intent.turn_id,
            plugin_id: intent.plugin_id,
            plugin_version: intent.plugin_version,
            request_digest: intent.request_digest,
        },
        target,
    )
}

pub(super) fn require_historical_artifact_target(
    tx: &Transaction<'_>,
    candidate: &ReconciliationCandidate,
    target: ExternalInvocationTarget<'_>,
) -> StorageResult<()> {
    crate::storage::approval_receipts::require_historical_artifact_approval_in(
        tx,
        &candidate.invocation_id,
    )?;
    check_approved_target(
        tx,
        ApprovedTarget {
            approval_id: &candidate.idempotency_key,
            invocation_id: &candidate.invocation_id,
            session_id: &candidate.session_id,
            turn_id: &candidate.turn_id,
            plugin_id: &candidate.plugin_id,
            plugin_version: &candidate.plugin_version,
            request_digest: &candidate.request_digest,
        },
        target,
    )
}

struct ApprovedTarget<'a> {
    approval_id: &'a str,
    invocation_id: &'a str,
    session_id: &'a str,
    turn_id: &'a str,
    plugin_id: &'a str,
    plugin_version: &'a str,
    request_digest: &'a str,
}

fn check_approved_target(
    tx: &Transaction<'_>,
    binding: ApprovedTarget<'_>,
    target: ExternalInvocationTarget<'_>,
) -> StorageResult<()> {
    if digest(binding.approval_id) != binding.invocation_id {
        return Err(StorageError::TurnConflict);
    }
    let record: Option<(String, String, String)> = tx
        .query_row(
            "SELECT r.policy_version, e.payload_json, e.payload_digest
             FROM approval_requests r JOIN events e ON e.event_id = r.approval_id || ':ApprovalRequested'
             WHERE r.approval_id = ?1 AND r.session_id = ?2 AND r.turn_id = ?3
                AND e.session_id = r.session_id AND e.turn_id = r.turn_id
                AND e.event_type = 'ApprovalRequested' AND e.event_version = 1
                AND e.payload_json IS NOT NULL AND e.payload_reference IS NULL",
            [binding.approval_id, binding.session_id, binding.turn_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()?;
    let Some((policy_version, payload, payload_digest)) = record else {
        return Err(StorageError::TurnConflict);
    };
    // 宿主审批策略版本使用冒号结尾的完整包 SHA-256。只有同一份批准可以授权该包。
    if !policy_version
        .rsplit_once(':')
        .is_some_and(|(policy, digest)| !policy.is_empty() && digest == target.package_digest)
        || digest(&payload) != payload_digest
    {
        return Err(StorageError::TurnConflict);
    }
    let overview: serde_json::Value =
        serde_json::from_str(&payload).map_err(|_| StorageError::TurnConflict)?;
    for (field, expected) in [
        ("approval_id", binding.approval_id),
        ("plugin_id", binding.plugin_id),
        ("plugin_version", binding.plugin_version),
        ("capability", target.capability),
        ("action", target.action),
        ("parameter_digest", binding.request_digest),
    ] {
        if overview[field].as_str() != Some(expected) {
            return Err(StorageError::TurnConflict);
        }
    }
    Ok(())
}

pub(super) fn matches_target(
    tx: &Transaction<'_>,
    invocation_id: &str,
    target: Option<ExternalInvocationTarget<'_>>,
) -> StorageResult<bool> {
    // 旧内建驱动与签名外部驱动不能复用或终结彼此的账本项。
    let present = tx
        .query_row(
            "SELECT package_digest IS ?2 AND capability IS ?3 AND action IS ?4
         FROM external_invocation_targets WHERE invocation_id = ?1",
            params![
                invocation_id,
                target.map(|value| value.package_digest),
                target.map(|value| value.capability),
                target.map(|value| value.action),
            ],
            |row| row.get::<_, bool>(0),
        )
        .optional()?;
    Ok(present.unwrap_or(target.is_none()))
}

pub(super) fn matches_artifact(invocation_id: &str, request_digest: &str, reference: &str) -> bool {
    is_file_digest(invocation_id)
        && is_file_digest(request_digest)
        && reference
            .strip_prefix("artifact:")
            .and_then(|proof| proof.split_once(':'))
            == Some((invocation_id, request_digest))
}

#[cfg(test)]
#[path = "../../../tests/unit/storage/invocation_dispatch/targeted/tests.rs"]
mod tests;
