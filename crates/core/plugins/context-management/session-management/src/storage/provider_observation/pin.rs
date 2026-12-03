//! 为同一 Turn 固定 Provider 及其外部工具装配摘要。

use crate::storage::{SqliteStore, StorageError, StorageResult};
pub use agent_runtime_contracts::{
    ProviderConfigBinding, ProviderTurnScope, TurnProviderBinding as StoredProviderConfigBinding,
};
use agent_runtime_contracts::{TurnProviderVerificationError, TurnProviderVerifier};
use core_contracts::model::ModelRef;
use rusqlite::{Connection, OptionalExtension, Transaction, params};

impl SqliteStore {
    /// 为执行、审批和审批续期读取精确绑定。状态版本校验和读取使用同一快照。
    pub fn load_turn_provider_config(
        &self,
        turn_id: &str,
        session_id: &str,
        expected_state_version: i64,
    ) -> StorageResult<Option<StoredProviderConfigBinding>> {
        self.with_read_transaction(|tx| {
            let current: bool = tx.query_row(
                "SELECT EXISTS(
                    SELECT 1 FROM turns JOIN sessions USING(session_id)
                    WHERE turn_id=?1 AND session_id=?2 AND turns.state_version=?3
                      AND turns.state IN ('Running', 'WaitingApproval', 'Suspended')
                      AND sessions.state IN ('Active', 'Idle')
                )",
                params![turn_id, session_id, expected_state_version],
                |row| row.get(0),
            )?;
            if !current {
                return Err(StorageError::TurnConflict);
            }
            load_binding(tx, turn_id)
        })
    }

    /// 已有绑定必须匹配。受信启动器可在首次真实派发前固定有工具的模型配置。
    pub fn verify_turn_provider_config(
        &self,
        scope: &ProviderTurnScope<'_>,
        binding: Option<ProviderConfigBinding<'_>>,
        pin_if_missing: bool,
    ) -> StorageResult<()> {
        if pin_if_missing {
            let binding = binding.ok_or(StorageError::TurnConflict)?;
            self.with_transaction(|transaction| {
                verify_scope(transaction, scope)?;
                bind(transaction, scope.turn_id, binding)
            })
        } else {
            self.with_read_transaction(|transaction| {
                verify_scope(transaction, scope)?;
                verify_binding(transaction, scope.turn_id, binding)
            })
        }
    }
}

impl TurnProviderVerifier for SqliteStore {
    fn verify_credential_scope(
        &self,
        turn: &str,
        scope: Option<&str>,
    ) -> Result<(), TurnProviderVerificationError> {
        self.verify_turn_model_credential_scope(turn, scope)
            .map_err(|error| match error {
                StorageError::Conflict(_) => TurnProviderVerificationError::Conflict,
                other => TurnProviderVerificationError::Backend(Box::new(other)),
            })
    }

    fn verify_provider_binding(
        &self,
        scope: &ProviderTurnScope<'_>,
        binding: Option<ProviderConfigBinding<'_>>,
        pin_if_missing: bool,
    ) -> Result<(), TurnProviderVerificationError> {
        self.verify_turn_provider_config(scope, binding, pin_if_missing)
            .map_err(|error| match error {
                StorageError::TurnConflict => TurnProviderVerificationError::Conflict,
                other => TurnProviderVerificationError::Backend(Box::new(other)),
            })
    }
}

pub(crate) fn bind(
    transaction: &Transaction<'_>,
    turn_id: &str,
    binding: ProviderConfigBinding<'_>,
) -> StorageResult<()> {
    // 接纳后不接受其他 Provider 或工具包装配。旧记录仅能在首次调用时补写。
    transaction.execute(
        "INSERT INTO turn_text_provider_bindings(turn_id, plugin_id, plugin_version, config_digest)
         VALUES (?1, ?2, ?3, ?4) ON CONFLICT(turn_id) DO NOTHING",
        params![
            turn_id,
            binding.plugin_id,
            binding.plugin_version,
            binding.config_digest
        ],
    )?;
    verify_binding(transaction, turn_id, Some(binding))
}

fn verify_scope(connection: &Connection, scope: &ProviderTurnScope<'_>) -> StorageResult<()> {
    let current = connection.query_row(
        "SELECT EXISTS(
            SELECT 1 FROM turns t JOIN sessions s USING(session_id) JOIN workspaces w USING(workspace_id)
            WHERE t.turn_id = ?1 AND t.session_id = ?2 AND t.state_version = ?3 AND t.state = 'Running'
             AND w.owner_id = ?4 AND w.workspace_id = ?5 AND s.state IN ('Active', 'Idle')
        )",
        params![scope.turn_id, scope.session_id, scope.turn_version, scope.owner_id, scope.workspace_id],
        |row| row.get::<_, bool>(0),
    )?;
    if !current {
        return Err(StorageError::TurnConflict);
    }
    Ok(())
}

fn verify_binding(
    connection: &Connection,
    turn_id: &str,
    expected: Option<ProviderConfigBinding<'_>>,
) -> StorageResult<()> {
    if let Some(saved) = load_binding(connection, turn_id)?
        && expected
            != Some(ProviderConfigBinding {
                plugin_id: &saved.plugin_id,
                plugin_version: &saved.plugin_version,
                config_digest: &saved.config_digest,
            })
    {
        return Err(StorageError::TurnConflict);
    }
    Ok(())
}

fn load_binding(
    connection: &Connection,
    turn_id: &str,
) -> StorageResult<Option<StoredProviderConfigBinding>> {
    Ok(connection
        .query_row(
            "SELECT p.plugin_id, p.plugin_version, p.config_digest, m.provider_id, m.model_id
             FROM turn_text_provider_bindings p LEFT JOIN turn_model_bindings m USING(turn_id)
             WHERE p.turn_id = ?1",
            [turn_id],
            |row| {
                let model = match row.get(3)? {
                    Some(provider_id) => Some(ModelRef {
                        provider_id,
                        model_id: row.get(4)?,
                    }),
                    None => None,
                };
                Ok(StoredProviderConfigBinding {
                    plugin_id: row.get(0)?,
                    plugin_version: row.get(1)?,
                    config_digest: row.get(2)?,
                    model,
                })
            },
        )
        .optional()?)
}
