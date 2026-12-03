//! 在线执行失败与重启恢复使用同一套未知副作用事实。

use super::{ExternalInvocationKind, ExternalInvocationTarget, targeted};
use crate::storage::{
    SqliteStore, StorageError, StorageResult, StoredTurn, TurnWrite,
    turn_restore::invocation::mark_unconfirmed,
    turn_state::{write_transition, write_turn_and_promote},
};
use rusqlite::{Transaction, params};

pub use agent_runtime_contracts::ReconciliationCandidate;

impl SqliteStore {
    /// 匹配当前运行版本与尚未确认的实际调用占位。
    pub fn pending_external_invocation(&self, turn: &str, version: i64) -> StorageResult<bool> {
        self.with_read_connection(|connection| {
            Ok(connection.query_row(PENDING, params![turn, version], |row| row.get(0))?)
        })
    }

    /// 在当前运行版本仍占用调用槽时进入对账。不存在未确认意图时拒绝转换。
    pub fn commit_invocation_reconcile(&self, change: TurnWrite<'_>) -> StorageResult<()> {
        if change.before.state != "Running"
            || change.after.state != "Reconcile"
            || change.before.version.checked_add(1) != Some(change.after.version)
        {
            return Err(StorageError::TurnConflict);
        }
        self.with_transaction(|transaction| {
            let has_pending: bool = transaction.query_row(
                PENDING,
                params![change.turn_id, change.before.version],
                |row| row.get(0),
            )?;
            if !has_pending {
                return Err(StorageError::TurnConflict);
            }
            mark_unconfirmed(
                transaction,
                &StoredTurn {
                    turn_id: change.turn_id.to_owned(),
                    session_id: change.session_id.to_owned(),
                    state: change.before.state.to_owned(),
                    state_version: change.before.version,
                },
            )?;
            write_transition(transaction, change, "TurnNeedsReconciliation")
        })
    }

    /// 只扫描指定种类和插件版本。不同驱动不能查询或确认彼此的调用。
    pub fn reconcilable_external_invocations(
        &self,
        kind: ExternalInvocationKind,
        plugin: &str,
        version: &str,
    ) -> StorageResult<Vec<ReconciliationCandidate>> {
        self.reconcilable_external_with(kind, plugin, version, None)
    }

    pub fn reconcilable_targeted_external_invocations(
        &self,
        kind: ExternalInvocationKind,
        plugin: &str,
        version: &str,
        target: ExternalInvocationTarget<'_>,
    ) -> StorageResult<Vec<ReconciliationCandidate>> {
        self.reconcilable_external_with(kind, plugin, version, Some(target))
    }

    /// 仅从持久对账槽获取精确包标识，供宿主按需重新验证历史签名。
    pub fn reconcilable_target_packages(
        &self,
        kind: ExternalInvocationKind,
        capability: &str,
        action: &str,
    ) -> StorageResult<Vec<(String, String, String)>> {
        self.with_read_connection(|connection| {
            let mut query = connection.prepare(
                "SELECT DISTINCT i.plugin_id, i.plugin_version, x.package_digest
                 FROM turns t JOIN invocations i
                    ON i.invocation_id = t.active_invocation_id AND i.turn_id = t.turn_id
                 JOIN external_invocation_targets x USING(invocation_id)
                 WHERE t.state = 'Reconcile' AND i.side_effect_state = 'OutcomeUnknown'
                   AND i.phase IN ('Started', 'Running') AND i.kind = ?1
                   AND x.capability = ?2 AND x.action = ?3
                 ORDER BY i.plugin_id, i.plugin_version, x.package_digest",
            )?;
            Ok(query
                .query_map(params![kind.as_str(), capability, action], |row| {
                    Ok((row.get(0)?, row.get(1)?, row.get(2)?))
                })?
                .collect::<Result<_, _>>()?)
        })
    }

    fn reconcilable_external_with(
        &self,
        kind: ExternalInvocationKind,
        plugin: &str,
        version: &str,
        target: Option<ExternalInvocationTarget<'_>>,
    ) -> StorageResult<Vec<ReconciliationCandidate>> {
        self.with_read_connection(|connection| {
            let mut statement = connection.prepare(
                "SELECT i.invocation_id, t.turn_id, t.session_id, t.state_version, i.request_digest,
                        coalesce(i.idempotency_key, '')
                 FROM turns t JOIN invocations i
                    ON i.invocation_id = t.active_invocation_id AND i.turn_id = t.turn_id
                 LEFT JOIN external_invocation_targets x USING(invocation_id)
                 WHERE t.state = 'Reconcile' AND i.side_effect_state = 'OutcomeUnknown'
                   AND i.phase IN ('Started', 'Running') AND i.plugin_id = ?1 AND i.plugin_version = ?2
                   AND i.kind = ?3 AND x.package_digest IS ?4 AND x.capability IS ?5 AND x.action IS ?6
                 ORDER BY t.turn_id",
            )?;
            Ok(statement.query_map(params![plugin, version, kind.as_str(),
                target.map(|value| value.package_digest),
                target.map(|value| value.capability),
                target.map(|value| value.action)], |row| Ok(ReconciliationCandidate {
                invocation_id: row.get(0)?,
                turn_id: row.get(1)?,
                session_id: row.get(2)?,
                state_version: row.get(3)?,
                request_digest: row.get(4)?,
                idempotency_key: row.get(5)?,
                kind,
                plugin_id: plugin.to_owned(),
                plugin_version: version.to_owned(),
            }))?.collect::<Result<Vec<_>, _>>()?)
        })
    }

    /// 证据已由受信任驱动核对。提交查询结果并结束中断的 Turn，不重放原工具。
    pub fn commit_reconciled_external_invocation(
        &self,
        change: TurnWrite<'_>,
        promotion: Option<TurnWrite<'_>>,
        candidate: &ReconciliationCandidate,
        result_reference: &str,
    ) -> StorageResult<()> {
        self.commit_reconciled_with(change, promotion, candidate, None, result_reference, |_| {
            Ok(())
        })
    }

    /// 重启只允许已经独立验证且精确匹配原意图的正向证明。
    pub fn commit_reconciled_targeted_invocation(
        &self,
        change: TurnWrite<'_>,
        promotion: Option<TurnWrite<'_>>,
        candidate: &ReconciliationCandidate,
        target: ExternalInvocationTarget<'_>,
        result_reference: &str,
    ) -> StorageResult<()> {
        if !targeted::matches_artifact(
            &candidate.invocation_id,
            &candidate.request_digest,
            result_reference,
        ) {
            return Err(StorageError::TurnConflict);
        }
        self.commit_reconciled_with(
            change,
            promotion,
            candidate,
            Some(target),
            result_reference,
            |_| Ok(()),
        )
    }

    /// 历史签名 Worker 仅可结算当初确已消费的审批，禁止借用其他调用或新版审批。
    pub fn commit_reconciled_historical_artifact(
        &self,
        change: TurnWrite<'_>,
        promotion: Option<TurnWrite<'_>>,
        candidate: &ReconciliationCandidate,
        target: ExternalInvocationTarget<'_>,
        result_reference: &str,
    ) -> StorageResult<()> {
        if candidate.kind != ExternalInvocationKind::Executor
            || target.capability != "executor.save_note"
            || target.action != "save_note"
            || !targeted::matches_artifact(
                &candidate.invocation_id,
                &candidate.request_digest,
                result_reference,
            )
        {
            return Err(StorageError::TurnConflict);
        }
        self.commit_reconciled_with(
            change,
            promotion,
            candidate,
            Some(target),
            result_reference,
            |tx| targeted::require_historical_artifact_target(tx, candidate, target),
        )
    }

    fn commit_reconciled_with(
        &self,
        change: TurnWrite<'_>,
        promotion: Option<TurnWrite<'_>>,
        candidate: &ReconciliationCandidate,
        target: Option<ExternalInvocationTarget<'_>>,
        result_reference: &str,
        validate: impl FnOnce(&Transaction<'_>) -> StorageResult<()>,
    ) -> StorageResult<()> {
        if change.before.state != "Reconcile"
            || change.after.state != "Failed"
            || change.before.version.checked_add(1) != Some(change.after.version)
            || change.turn_id != candidate.turn_id
            || change.session_id != candidate.session_id
            || change.before.version != candidate.state_version
            || !super::valid_field(result_reference)
        {
            return Err(StorageError::TurnConflict);
        }
        self.with_durable_transaction(|transaction| {
            if !targeted::matches_target(transaction, &candidate.invocation_id, target)? {
                return Err(StorageError::TurnConflict);
            }
            validate(transaction)?;
            if transaction.execute(
                "UPDATE turns SET active_invocation_id = NULL
                 WHERE turn_id = ?1 AND session_id = ?2 AND state = 'Reconcile'
                     AND state_version = ?3 AND active_invocation_id = ?4",
                params![
                    change.turn_id,
                    change.session_id,
                    change.before.version,
                    candidate.invocation_id
                ],
            )? != 1
            {
                return Err(StorageError::TurnConflict);
            }
            let now = super::timestamp(transaction)?;
            if transaction.execute(
                "UPDATE invocations SET phase = 'Completed', side_effect_state = 'Completed',
                    completed_at = ?3, result_reference = ?4
                 WHERE invocation_id = ?1 AND turn_id = ?2 AND request_digest = ?5
                    AND kind = ?6 AND plugin_id = ?7 AND plugin_version = ?8
                    AND coalesce(idempotency_key, '') = ?9
                    AND phase IN ('Started', 'Running') AND side_effect_state = 'OutcomeUnknown'",
                params![
                    candidate.invocation_id,
                    candidate.turn_id,
                    now,
                    result_reference,
                    candidate.request_digest,
                    candidate.kind.as_str(),
                    candidate.plugin_id,
                    candidate.plugin_version,
                    candidate.idempotency_key,
                ],
            )? != 1
            {
                return Err(StorageError::TurnConflict);
            }
            // 对账结果写入后才释放 Session 槽，并在同一事务启动原队首。
            let payload = serde_json::json!({"invocation_id": candidate.invocation_id}).to_string();
            crate::storage::events::append_event_to(
                transaction,
                &super::event_id(&candidate.invocation_id, "InvocationReconciled"),
                &candidate.session_id,
                Some(&candidate.turn_id),
                "InvocationReconciled",
                1,
                Some(&payload),
                &super::digest(&payload),
                None,
                &now,
            )?;
            write_turn_and_promote(
                transaction,
                change,
                promotion,
                "TurnFailedAfterReconciliation",
            )
        })
    }
}

const PENDING: &str = "SELECT EXISTS(SELECT 1 FROM turns t JOIN invocations i
    ON i.invocation_id = t.active_invocation_id AND i.turn_id = t.turn_id
 WHERE t.turn_id = ?1 AND t.state = 'Running' AND t.state_version = ?2
    AND i.phase IN ('Started', 'Running') AND i.side_effect_state = 'IntentRecorded')";
