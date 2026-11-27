//! 内建纯文本 Provider 的只读调用账本。

use crate::storage::{SqliteStore, StorageError, StorageResult, events::append_event_to};
use rusqlite::{Transaction, params};
use sha2::{Digest, Sha256};

mod pin;
pub(crate) use pin::bind;
pub use pin::{ProviderConfigBinding, ProviderTurnScope, StoredProviderConfigBinding};

pub struct ProviderCallStart<'a> {
    pub invocation_id: &'a str,
    pub session_id: &'a str,
    pub turn_id: &'a str,
    pub turn_version: i64,
    pub owner_id: &'a str,
    pub workspace_id: &'a str,
    pub plugin_id: &'a str,
    pub plugin_version: &'a str,
    pub config_digest: &'a str,
    pub request_digest: &'a str,
    pub budget_snapshot: &'a str,
}

pub enum ProviderCallResult<'a> {
    Completed,
    Cancelled,
    Failed(&'a str),
}

impl SqliteStore {
    /// 先写预算、派发意图和事件。只读调用与外部副作用占位分开。
    pub fn record_text_provider_start(&self, call: ProviderCallStart<'_>) -> StorageResult<()> {
        self.with_durable_transaction(|transaction| {
            let now = timestamp(transaction)?;
            let updated = transaction.execute(
                "UPDATE turns SET budget_snapshot_json = ?4
                 WHERE turn_id = ?1 AND session_id = ?2 AND state_version = ?3 AND state = 'Running'
                   AND active_invocation_id IS NULL
                   AND NOT EXISTS (SELECT 1 FROM invocations i WHERE i.turn_id = ?1
                     AND (i.phase IN ('Started', 'Running') OR i.side_effect_state = 'OutcomeUnknown'))
                   AND EXISTS (SELECT 1 FROM sessions s JOIN workspaces w USING(workspace_id)
                     WHERE s.session_id = ?2 AND s.workspace_id = ?5 AND w.owner_id = ?6
                       AND s.state IN ('Active', 'Idle'))",
                params![call.turn_id, call.session_id, call.turn_version, call.budget_snapshot,
                    call.workspace_id, call.owner_id],
            )?;
            if updated != 1 {
                return Err(StorageError::TurnConflict);
            }
            pin::bind(transaction, call.turn_id, ProviderConfigBinding {
                plugin_id: call.plugin_id,
                plugin_version: call.plugin_version,
                config_digest: call.config_digest,
            })?;
            transaction.execute(
                "INSERT INTO invocations(invocation_id, turn_id, kind, plugin_id, plugin_version,
                        idempotency_key, request_digest, phase, side_effect_state, started_at)
                 VALUES (?1, ?2, 'TextProvider', ?3, ?4, ?1, ?5, 'Started', 'None', ?6)",
                params![call.invocation_id, call.turn_id, call.plugin_id, call.plugin_version,
                    call.request_digest, now],
            )?;
            fact(transaction, call.invocation_id, call.session_id, call.turn_id, "ProviderCallStarted", "Started", None, &now)
        })
    }

    pub fn record_text_provider_finish(
        &self,
        id: &str,
        session: &str,
        turn: &str,
        result: ProviderCallResult<'_>,
    ) -> StorageResult<()> {
        self.with_transaction(|transaction| finish(transaction, id, session, turn, result))
    }

    /// 结果事实和核定用量一起提交。已被取消的版本只关闭调用记录。
    pub fn record_text_provider_finish_with_budget(
        &self,
        id: &str,
        session: &str,
        turn: &str,
        version: i64,
        result: ProviderCallResult<'_>,
        budget_snapshot: &str,
    ) -> StorageResult<()> {
        self.with_durable_transaction(|transaction| {
            finish(transaction, id, session, turn, result)?;
            transaction.execute(
                "UPDATE turns SET budget_snapshot_json = ?4
                 WHERE turn_id = ?1 AND session_id = ?2 AND state_version = ?3 AND state = 'Running'",
                params![turn, session, version, budget_snapshot],
            )?;
            Ok(())
        })
    }
}

/// 崩溃中断纯文本运算时，关闭原调用账本，Turn 仍遵循现有暂停恢复规则。
pub(super) fn close_interrupted(
    transaction: &Transaction<'_>,
    turn_id: Option<&str>,
) -> StorageResult<()> {
    let open = {
        let mut statement = transaction.prepare(
            "SELECT i.invocation_id, t.session_id, i.turn_id
             FROM invocations i JOIN turns t USING(turn_id) JOIN sessions s USING(session_id)
             WHERE i.kind = 'TextProvider' AND i.phase = 'Started' AND i.side_effect_state = 'None'
               AND s.state NOT IN ('RecoveryError','Recovering')
               AND (?1 IS NULL OR i.turn_id = ?1)
             ORDER BY i.invocation_id",
        )?;
        statement
            .query_map([turn_id], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?
    };
    for (id, session, turn) in open {
        finish(
            transaction,
            &id,
            &session,
            &turn,
            ProviderCallResult::Cancelled,
        )?;
    }
    Ok(())
}

fn finish(
    transaction: &Transaction<'_>,
    id: &str,
    session: &str,
    turn: &str,
    result: ProviderCallResult<'_>,
) -> StorageResult<()> {
    let (phase, category) = match result {
        ProviderCallResult::Completed => ("Completed", None),
        ProviderCallResult::Cancelled => ("Cancelled", Some("cancelled")),
        ProviderCallResult::Failed(category) => ("Failed", Some(category)),
    };
    let now = timestamp(transaction)?;
    let changed = transaction.execute(
        "UPDATE invocations SET phase = ?4, error_category = ?5, completed_at = ?6
         WHERE invocation_id = ?1 AND turn_id = ?3 AND kind = 'TextProvider'
           AND phase = 'Started' AND side_effect_state = 'None'
           AND EXISTS (SELECT 1 FROM turns WHERE turn_id = ?3 AND session_id = ?2)",
        params![id, session, turn, phase, category, now],
    )?;
    if changed != 1 {
        return Err(StorageError::TurnConflict);
    }
    fact(
        transaction,
        id,
        session,
        turn,
        "ProviderCallFinished",
        phase,
        category,
        &now,
    )
}

#[allow(clippy::too_many_arguments)]
fn fact(
    transaction: &Transaction<'_>,
    id: &str,
    session: &str,
    turn: &str,
    kind: &str,
    phase: &str,
    category: Option<&str>,
    now: &str,
) -> StorageResult<()> {
    // 事件不包含提示词、模型回答、访问地址或凭据。
    let payload =
        serde_json::json!({"invocation_id": id, "phase": phase, "error_category": category})
            .to_string();
    let digest = format!("{:x}", Sha256::digest(payload.as_bytes()));
    append_event_to(
        transaction,
        &format!("{id}:{kind}"),
        session,
        Some(turn),
        kind,
        1,
        Some(&payload),
        &digest,
        None,
        now,
    )?;
    Ok(())
}

fn timestamp(transaction: &Transaction<'_>) -> StorageResult<String> {
    Ok(
        transaction.query_row("SELECT strftime('%Y-%m-%dT%H:%M:%fZ', 'now')", [], |row| {
            row.get(0)
        })?,
    )
}
