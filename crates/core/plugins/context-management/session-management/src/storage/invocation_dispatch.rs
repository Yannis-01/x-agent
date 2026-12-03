//! 外部调用的派发意图、幂等判定和已确认结果。

use crate::storage::{
    ApprovalBindingRecord, SqliteStore, StorageError, StorageResult, events::append_event_to,
    turn_state::ensure_execution_slot,
};
use rusqlite::{OptionalExtension, Transaction, params};
use sha2::{Digest, Sha256};

mod ledger;
mod reconcile;
mod targeted;
mod unpublished;
pub use reconcile::ReconciliationCandidate;
pub use targeted::ExternalInvocationTarget;
pub(crate) use unpublished::has_unpublished_invocation_evidence;

pub use agent_runtime_contracts::{
    ExternalInvocationIntent, ExternalInvocationKind, InvocationAdmission,
};

impl SqliteStore {
    /// 精确重试只能读取原调用已提交的结果引用。
    pub fn confirmed_external_result(
        &self,
        intent: ExternalInvocationIntent<'_>,
    ) -> StorageResult<Option<String>> {
        self.confirmed_external_result_with(intent, None)
    }

    fn confirmed_external_result_with(
        &self,
        intent: ExternalInvocationIntent<'_>,
        target: Option<ExternalInvocationTarget<'_>>,
    ) -> StorageResult<Option<String>> {
        validate_intent(&intent)?;
        self.with_read_transaction(|transaction| {
            Ok(
                read_existing(transaction, &intent, target)?.and_then(|row| {
                    if row.phase == "Completed" && row.side_effect_state == "Completed" {
                        row.result_reference.filter(|reference| {
                            target.is_none()
                                || targeted::matches_artifact(
                                    intent.invocation_id,
                                    intent.request_digest,
                                    reference,
                                )
                        })
                    } else {
                        None
                    }
                }),
            )
        })
    }

    /// 应用完成授权后提交派发意图。只有首次提交的 Committed 允许派发。
    pub fn record_external_invocation(
        &self,
        intent: ExternalInvocationIntent<'_>,
    ) -> StorageResult<InvocationAdmission> {
        self.record_external_with(intent, None, |_| Ok(()))
    }

    /// 受审批操作必须在同一事务核对消费记录，提交后才允许调用实际能力。
    pub fn record_authorized_external_invocation(
        &self,
        intent: ExternalInvocationIntent<'_>,
        approval: &ApprovalBindingRecord<'_>,
        now: u64,
    ) -> StorageResult<InvocationAdmission> {
        self.record_authorized_external_with(intent, approval, now, None)
    }

    fn record_authorized_external_with(
        &self,
        intent: ExternalInvocationIntent<'_>,
        approval: &ApprovalBindingRecord<'_>,
        now: u64,
        target: Option<ExternalInvocationTarget<'_>>,
    ) -> StorageResult<InvocationAdmission> {
        if approval.turn_id != intent.turn_id
            || approval.session_id != intent.session_id
            || approval.approval_id != intent.idempotency_key
        {
            return Err(StorageError::TurnConflict);
        }
        self.record_external_with(intent, target, |transaction| {
            let matches: bool = transaction.query_row(
                "SELECT EXISTS(SELECT 1 FROM approval_requests WHERE approval_id = ?1
                    AND plugin_id = ?2 AND parameter_digest = ?3)",
                params![
                    approval.approval_id,
                    intent.plugin_id,
                    intent.request_digest
                ],
                |row| row.get(0),
            )?;
            if !matches {
                return Err(StorageError::TurnConflict);
            }
            crate::storage::approval_receipts::require_consumed_approval_in(
                transaction,
                approval,
                intent.turn_state_version,
                now,
            )?;
            if let Some(target) = target {
                targeted::require_approved_target(transaction, &intent, target)?;
            }
            Ok(())
        })
    }

    fn record_external_with(
        &self,
        intent: ExternalInvocationIntent<'_>,
        target: Option<ExternalInvocationTarget<'_>>,
        authorize: impl FnOnce(&Transaction<'_>) -> StorageResult<()>,
    ) -> StorageResult<InvocationAdmission> {
        validate_intent(&intent)?;
        self.with_durable_transaction(|transaction| {
            authorize(transaction)?;
            if read_existing(transaction, &intent, target)?.is_some() {
                return Ok(InvocationAdmission::Existing);
            }
            ensure_execution_slot(transaction, intent.session_id, intent.turn_id)?;
            // 文本 Provider 的重试记录还包含实测用量和原始截止时间，只更新其中的执行计数。
            let changed = transaction.execute(
                "UPDATE turns SET active_invocation_id = ?4, budget_snapshot_json = CASE
                    WHEN json_type(budget_snapshot_json, '$.budget') = 'object' THEN
                        json_set(budget_snapshot_json,
                            '$.budget.used_steps', json_extract(?5, '$.used_steps'),
                            '$.budget.used_tool_calls', json_extract(?5, '$.used_tool_calls'))
                    ELSE ?5 END
                 WHERE turn_id = ?1 AND session_id = ?2 AND state = 'Running'
                   AND state_version = ?3 AND active_invocation_id IS NULL
                   AND CASE WHEN json_valid(budget_snapshot_json) THEN
                       (json_type(budget_snapshot_json, '$.budget') IS NOT 'object'
                        OR (json_type(?5, '$.used_steps') = 'integer'
                           AND json_type(?5, '$.used_tool_calls') = 'integer'
                           AND json_extract(?5, '$.used_steps') BETWEEN
                               json_extract(budget_snapshot_json, '$.budget.used_steps') AND
                               json_extract(budget_snapshot_json, '$.budget.max_steps')
                           AND json_extract(?5, '$.used_tool_calls') BETWEEN
                               json_extract(budget_snapshot_json, '$.budget.used_tool_calls') AND
                               json_extract(budget_snapshot_json, '$.budget.max_tool_calls')))
                       ELSE 0 END
                   AND NOT EXISTS(SELECT 1 FROM invocations i WHERE i.turn_id = ?1
                       AND (i.phase IN ('Started', 'Running') OR i.side_effect_state = 'OutcomeUnknown'))",
                params![intent.turn_id, intent.session_id, intent.turn_state_version,
                    intent.invocation_id, intent.budget_snapshot_json],
            )?;
            if changed != 1 {
                return Err(StorageError::TurnConflict);
            }
            let now = timestamp(transaction)?;
            transaction.execute(
                "INSERT INTO invocations(invocation_id, turn_id, kind, plugin_id, plugin_version,
                    idempotency_key, request_digest, phase, side_effect_state, started_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 'Started', 'IntentRecorded', ?8)",
                params![intent.invocation_id, intent.turn_id, intent.kind.as_str(),
                    intent.plugin_id, intent.plugin_version, intent.idempotency_key, intent.request_digest, now],
            )?;
            if let Some(target) = target {
                targeted::insert(transaction, &intent, target)?;
            }
            append_fact(transaction, &intent, "InvocationStarted", &now)?;
            Ok(InvocationAdmission::Committed)
        })
    }

    /// 已确认结果与释放调用占位合并提交。执行中断留下意图，由启动恢复处理。
    pub fn record_confirmed_invocation(
        &self,
        intent: ExternalInvocationIntent<'_>,
        result_reference: &str,
    ) -> StorageResult<InvocationAdmission> {
        self.record_confirmed_with(intent, None, result_reference)
    }

    fn record_confirmed_with(
        &self,
        intent: ExternalInvocationIntent<'_>,
        target: Option<ExternalInvocationTarget<'_>>,
        result_reference: &str,
    ) -> StorageResult<InvocationAdmission> {
        validate_intent(&intent)?;
        if !valid_field(result_reference) {
            return Err(StorageError::TurnConflict);
        }
        self.with_durable_transaction(|transaction| {
            let Some(existing) = read_existing(transaction, &intent, target)? else {
                return Err(StorageError::TurnConflict);
            };
            if existing.phase == "Completed"
                && existing.side_effect_state == "Completed"
                && existing.result_reference.as_deref() == Some(result_reference)
            {
                return Ok(InvocationAdmission::Existing);
            }
            if existing.phase != "Started" || existing.side_effect_state != "IntentRecorded" {
                return Err(StorageError::TurnConflict);
            }
            let changed = transaction.execute(
                "UPDATE turns SET active_invocation_id = NULL
                 WHERE turn_id = ?1 AND session_id = ?2 AND state_version = ?3
                   AND state = 'Running' AND active_invocation_id = ?4",
                params![
                    intent.turn_id,
                    intent.session_id,
                    intent.turn_state_version,
                    intent.invocation_id
                ],
            )?;
            if changed != 1 {
                return Err(StorageError::TurnConflict);
            }
            let now = timestamp(transaction)?;
            transaction.execute(
                "UPDATE invocations SET phase = 'Completed', side_effect_state = 'Completed',
                    completed_at = ?2, result_reference = ?3 WHERE invocation_id = ?1",
                params![intent.invocation_id, now, result_reference],
            )?;
            append_fact(transaction, &intent, "InvocationCompleted", &now)?;
            Ok(InvocationAdmission::Committed)
        })
    }
}

fn validate_intent(intent: &ExternalInvocationIntent<'_>) -> StorageResult<()> {
    if intent.turn_state_version < 0
        || ![
            intent.invocation_id,
            intent.turn_id,
            intent.session_id,
            intent.plugin_id,
            intent.plugin_version,
            intent.idempotency_key,
        ]
        .into_iter()
        .all(valid_field)
        || intent.request_digest.len() != 64
        || !intent
            .request_digest
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
        || serde_json::from_str::<serde_json::Map<String, serde_json::Value>>(
            intent.budget_snapshot_json,
        )
        .is_err()
    {
        return Err(StorageError::TurnConflict);
    }
    Ok(())
}

struct ExistingInvocation {
    matches: bool,
    phase: String,
    side_effect_state: String,
    result_reference: Option<String>,
}

fn read_existing(
    transaction: &Transaction<'_>,
    intent: &ExternalInvocationIntent<'_>,
    target: Option<ExternalInvocationTarget<'_>>,
) -> StorageResult<Option<ExistingInvocation>> {
    let record = transaction.query_row(
        "SELECT i.invocation_id = ?3 AND t.session_id = ?4 AND i.kind = ?5
                AND i.plugin_id = ?6 AND i.plugin_version = ?7 AND i.request_digest = ?8
                AND (CASE WHEN json_valid(e.payload_json) THEN json_extract(e.payload_json, '$.turn_state_version') END) IS ?9
                AND (CASE WHEN json_valid(e.payload_json) THEN json_extract(e.payload_json, '$.budget_digest') END) IS ?11,
                i.phase, i.side_effect_state, i.result_reference
         FROM invocations i JOIN turns t USING(turn_id)
         LEFT JOIN events e ON e.event_id = ?10 AND e.turn_id = i.turn_id
             AND e.session_id = t.session_id AND e.event_type = 'InvocationStarted'
             AND e.event_version = 1
         WHERE i.turn_id = ?1 AND i.idempotency_key = ?2",
        params![intent.turn_id, intent.idempotency_key, intent.invocation_id, intent.session_id,
            intent.kind.as_str(), intent.plugin_id, intent.plugin_version, intent.request_digest,
            intent.turn_state_version, event_id(intent.invocation_id, "InvocationStarted"), digest(intent.budget_snapshot_json)],
        |row| Ok(ExistingInvocation { matches: row.get(0)?, phase: row.get(1)?,
            side_effect_state: row.get(2)?, result_reference: row.get(3)? }),
    ).optional()?;
    if let Some(row) = &record
        && (!row.matches || !targeted::matches_target(transaction, intent.invocation_id, target)?)
    {
        return Err(StorageError::DuplicateIdempotency);
    }
    Ok(record)
}

fn append_fact(
    transaction: &Transaction<'_>,
    intent: &ExternalInvocationIntent<'_>,
    kind: &str,
    now: &str,
) -> StorageResult<()> {
    let payload = serde_json::json!({
        "invocation_id": intent.invocation_id,
        "turn_state_version": intent.turn_state_version,
        "budget_digest": digest(intent.budget_snapshot_json),
    })
    .to_string();
    append_event_to(
        transaction,
        &event_id(intent.invocation_id, kind),
        intent.session_id,
        Some(intent.turn_id),
        kind,
        1,
        Some(&payload),
        &digest(&payload),
        None,
        now,
    )?;
    Ok(())
}

fn event_id(invocation_id: &str, kind: &str) -> String {
    format!(
        "invocation:{kind}:{:x}",
        Sha256::digest(invocation_id.as_bytes())
    )
}

fn timestamp(transaction: &Transaction<'_>) -> StorageResult<String> {
    Ok(
        transaction.query_row("SELECT strftime('%Y-%m-%dT%H:%M:%fZ', 'now')", [], |row| {
            row.get(0)
        })?,
    )
}

fn valid_field(value: &str) -> bool {
    !value.trim().is_empty() && !value.chars().any(char::is_control)
}

fn digest(value: &str) -> String {
    format!("{:x}", Sha256::digest(value.as_bytes()))
}
