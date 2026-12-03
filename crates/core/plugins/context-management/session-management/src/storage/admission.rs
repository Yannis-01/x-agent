//! 消息、Turn 与队列的原子接纳。

use crate::storage::provider_observation::{ProviderConfigBinding, bind};
use crate::storage::turn_state::{TurnVersion, TurnWrite, ensure_execution_slot, write_transition};
use crate::storage::{SqliteStore, StorageError, StorageResult, events::append_event_to};
use rusqlite::{OptionalExtension, Transaction, params};

mod contract;
use sha2::{Digest, Sha256};

/// 同一次接纳事务使用的输入、版本快照和队列标识。
pub struct MessageTurnAdmission<'a> {
    pub turn_id: &'a str,
    pub session_id: &'a str,
    pub branch_id: &'a str,
    pub input_message_id: &'a str,
    pub config_snapshot_id: &'a str,
    pub plugin_versions_json: &'a str,
    pub secret_reference_versions_json: &'a str,
    pub budget_snapshot_json: &'a str,
    pub queue_entry_id: &'a str,
    pub request_id: &'a str,
    pub idempotency_key: &'a str,
    pub input_reference: &'a str,
    pub role: &'a str,
    pub content_json: Option<&'a str>,
    pub content_digest: &'a str,
    pub now: &'a str,
}

/// 区分刚提交的请求和 SQLite 中的既有请求，避免恢复期间重复激活。
#[derive(Debug, Eq, PartialEq)]
pub enum AdmissionOutcome {
    Committed(i64),
    Existing(i64),
}

impl SqliteStore {
    #[allow(clippy::too_many_arguments)]
    pub fn create_message_turn_and_admit_queue(
        &self,
        turn_id: &str,
        session_id: &str,
        branch_id: &str,
        input_message_id: &str,
        config_snapshot_id: &str,
        plugin_versions_json: &str,
        secret_reference_versions_json: &str,
        budget_snapshot_json: &str,
        queue_entry_id: &str,
        request_id: &str,
        idempotency_key: &str,
        input_reference: &str,
        role: &str,
        content_json: Option<&str>,
        content_digest: &str,
        now: &str,
    ) -> StorageResult<i64> {
        let outcome = self.admit_message_turn(MessageTurnAdmission {
            turn_id,
            session_id,
            branch_id,
            input_message_id,
            config_snapshot_id,
            plugin_versions_json,
            secret_reference_versions_json,
            budget_snapshot_json,
            queue_entry_id,
            request_id,
            idempotency_key,
            input_reference,
            role,
            content_json,
            content_digest,
            now,
        })?;
        match outcome {
            AdmissionOutcome::Committed(sequence) | AdmissionOutcome::Existing(sequence) => {
                Ok(sequence)
            }
        }
    }

    /// 接纳输入并原子写入消息、Turn、队列；重试时返回原持久记录。
    pub fn admit_message_turn(
        &self,
        request: MessageTurnAdmission<'_>,
    ) -> StorageResult<AdmissionOutcome> {
        self.admit_turn_with_state(request, None, None, None)
    }

    /// 接纳初始状态和执行槽，若有等待队首则同时提交它的启动迁移。
    pub fn admit_local_turn(
        &self,
        request: MessageTurnAdmission<'_>,
        state: TurnVersion<'_>,
        capabilities_json: &str,
        promotion: Option<TurnWrite<'_>>,
    ) -> StorageResult<AdmissionOutcome> {
        self.admit_scoped_local_turn(request, state, capabilities_json, promotion, None)
    }

    /// 在接纳事务内读取固定部署槽位的活动凭据版本。
    pub fn admit_scoped_local_turn(
        &self,
        request: MessageTurnAdmission<'_>,
        state: TurnVersion<'_>,
        capabilities_json: &str,
        promotion: Option<TurnWrite<'_>>,
        model_scope: Option<&str>,
    ) -> StorageResult<AdmissionOutcome> {
        self.admit_local_turn_with_binding(
            request,
            state,
            capabilities_json,
            promotion,
            model_scope,
            None,
        )
    }

    /// 将模型与动态能力的装配身份和队列项写入同一事务。
    pub fn admit_local_turn_with_binding(
        &self,
        request: MessageTurnAdmission<'_>,
        state: TurnVersion<'_>,
        capabilities_json: &str,
        promotion: Option<TurnWrite<'_>>,
        model_scope: Option<&str>,
        provider: Option<ProviderConfigBinding<'_>>,
    ) -> StorageResult<AdmissionOutcome> {
        self.admit_turn_with_state(
            request,
            Some((state, capabilities_json, promotion)),
            model_scope,
            provider,
        )
    }

    fn admit_turn_with_state(
        &self,
        request: MessageTurnAdmission<'_>,
        initial: Option<(TurnVersion<'_>, &str, Option<TurnWrite<'_>>)>,
        model_scope: Option<&str>,
        provider: Option<ProviderConfigBinding<'_>>,
    ) -> StorageResult<AdmissionOutcome> {
        self.with_immediate_write_transaction(|db| {
            self.check_turn_schema(db)?;
            self.admit_in_transaction(db, request, initial, model_scope, provider, None)
        })
    }

    fn admit_in_transaction(
        &self,
        transaction: &Transaction<'_>,
        request: MessageTurnAdmission<'_>,
        initial: Option<(TurnVersion<'_>, &str, Option<TurnWrite<'_>>)>,
        model_scope: Option<&str>,
        provider: Option<ProviderConfigBinding<'_>>,
        model_binding_json: Option<&str>,
    ) -> StorageResult<AdmissionOutcome> {
        let MessageTurnAdmission {
            turn_id,
            session_id,
            branch_id,
            input_message_id,
            config_snapshot_id,
            plugin_versions_json,
            secret_reference_versions_json,
            budget_snapshot_json,
            queue_entry_id,
            request_id,
            idempotency_key,
            input_reference,
            role,
            content_json,
            content_digest,
            now,
        } = request;
        // 队列键属于 Session。已有记录仅可回放原请求、原 Turn 和原消息。
        if let Some((sequence, matches)) = transaction
            .query_row(
                "SELECT q.queue_sequence, CASE WHEN q.request_id = ?3 AND q.input_reference = ?4
                    AND q.queue_entry_id = ?10
                    AND t.turn_id = ?5 AND t.branch_id = ?11
                    AND m.message_id = ?6 AND m.role = ?7 AND m.branch_id = ?11
                    AND m.content_json IS ?8 AND m.content_digest = ?9 THEN 1 ELSE 0 END
                 FROM queue_entries q
                 LEFT JOIN turn_queue_links l ON l.queue_entry_id = q.queue_entry_id
                 LEFT JOIN turns t ON t.session_id = q.session_id AND t.turn_id = l.turn_id
                 LEFT JOIN messages m ON m.message_id = t.input_message_id AND m.session_id = t.session_id
                 WHERE q.session_id = ?1 AND q.idempotency_key = ?2",
                params![session_id, idempotency_key, request_id, input_reference, turn_id,
                        input_message_id, role, content_json, content_digest, queue_entry_id, branch_id],
                |row| Ok((row.get(0)?, row.get::<_, bool>(1)?)),
            )
            .optional()?
        {
            if matches {
                return Ok(AdmissionOutcome::Existing(sequence));
            }
            return Err(StorageError::DuplicateIdempotency);
        }

        let initial_state = initial.as_ref().map_or(
            TurnVersion {
                state: "Created",
                version: 0,
            },
            |(state, _, _)| *state,
        );
        if initial.is_some()
            && !matches!(
                (initial_state.state, initial_state.version),
                ("Running", 2) | ("Admitted", 1)
            )
        {
            return Err(StorageError::Conflict("invalid initial Turn state".into()));
        }
        if initial_state.state == "Running" {
            ensure_execution_slot(transaction, session_id, turn_id)?;
        } else {
            crate::storage::session_lifecycle::require_open_session(transaction, session_id)?;
        }
        // 两个外键只能分别验证 ID 的存在性，分支与 Session 必须用组合条件绑定。
        let branch_versions: Option<(String, String)> = transaction
            .query_row(
                "SELECT config_snapshot_id, plugin_versions_json FROM session_branches
             WHERE session_id = ?1 AND branch_id = ?2",
                params![session_id, branch_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        let Some((branch_config, branch_plugins)) = branch_versions else {
            return Err(StorageError::NotFound("branch".into()));
        };
        // 新 Turn 固定当时生效的实例配置。分支历史版本和原有 Turn 不随发布改写。
        let active_config = if initial.is_some() {
            crate::storage::profile_snapshots::active_profile_id(transaction)?
        } else {
            None
        };
        let (config_snapshot_id, plugin_versions_json) = if initial.is_some() {
            (
                active_config.as_deref().unwrap_or(&branch_config),
                branch_plugins.as_str(),
            )
        } else {
            (config_snapshot_id, plugin_versions_json)
        };
        let model_pin = model_scope
            .map(|scope| crate::storage::model_credentials::active_assignment(transaction, scope))
            .transpose()?;
        let secret_reference_versions_json = model_pin
            .as_deref()
            .unwrap_or(secret_reference_versions_json);
        transaction.execute(
            "INSERT INTO messages(message_id, session_id, branch_id, turn_id, role, content_json, content_digest, created_at) VALUES (?1, ?2, ?3, NULL, ?4, ?5, ?6, ?7)",
            params![input_message_id, session_id, branch_id, role, content_json, content_digest, now],
        )?;
        transaction.execute(
            "INSERT INTO turns(turn_id, session_id, branch_id, state, state_version, input_message_id, config_snapshot_id, plugin_versions_json, secret_reference_versions_json, budget_snapshot_json, created_at, updated_at) VALUES (?1, ?2, ?3, ?10, ?11, ?4, ?5, ?6, ?7, ?8, ?9, ?9)",
            params![turn_id, session_id, branch_id, input_message_id, config_snapshot_id, plugin_versions_json, secret_reference_versions_json, budget_snapshot_json, now, initial_state.state, initial_state.version],
        )?;
        if let Some(binding) = provider {
            bind(transaction, turn_id, binding)?;
        }
        let count: i64 = transaction.query_row(
            "SELECT COUNT(*) FROM queue_entries WHERE session_id = ?1 AND state IN ('Admitted', 'Queued', 'Running')",
            params![session_id],
            |row| row.get(0),
        )?;
        if count >= self.queue_limit {
            return Err(StorageError::QueueFull);
        }
        let current: i64 = transaction.query_row(
            "SELECT COALESCE(MAX(queue_sequence), 0) FROM queue_entries WHERE session_id = ?1",
            params![session_id],
            |row| row.get(0),
        )?;
        let sequence = current
            .checked_add(1)
            .ok_or_else(|| StorageError::Conflict("queue sequence exhausted".into()))?;
        let queue_state = if initial_state.state == "Running" {
            "Running"
        } else {
            "Queued"
        };
        transaction.execute(
            "INSERT INTO queue_entries(queue_entry_id, session_id, request_id, idempotency_key, queue_sequence, input_reference, state, admitted_at, consumed_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?8, ?7, CASE WHEN ?8 = 'Running' THEN ?7 END)",
            params![queue_entry_id, session_id, request_id, idempotency_key, sequence, input_reference, now, queue_state],
        )?;
        if let Some((_, capabilities, _)) = &initial {
            transaction.execute(
                "INSERT INTO turn_admission_receipts(queue_entry_id, turn_id, client_capabilities_json,
                     admitted_state, admitted_version) VALUES (?1, ?2, ?3, ?4, ?5)",
                params![queue_entry_id, turn_id, capabilities, initial_state.state, initial_state.version],
            )?;
        }
        let (payload, occurred_at): (String, String) = transaction.query_row(
            "SELECT json_patch(
                         json_object('turn_id', ?1, 'queue_sequence', ?2, 'state', ?3, 'state_version', ?4, 'branch_id', ?5),
                         CASE WHEN ?6 IS NULL THEN '{}' ELSE json_object('model_binding', json(?6)) END
                    ),
                    strftime('%Y-%m-%dT%H:%M:%fZ', 'now')",
            params![turn_id, sequence, initial_state.state, initial_state.version, branch_id, model_binding_json],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        append_event_to(
            transaction,
            &format!("{turn_id}:accepted"),
            session_id,
            Some(turn_id),
            "TurnAccepted",
            1,
            Some(&payload),
            &format!("{:x}", Sha256::digest(payload.as_bytes())),
            None,
            &occurred_at,
        )?;
        if let Some((_, _, Some(promotion))) = initial {
            if promotion.session_id != session_id
                || promotion.before.state != "Admitted"
                || promotion.after.state != "Running"
            {
                return Err(StorageError::TurnConflict);
            }
            write_transition(transaction, promotion, "TurnStarted")?;
        }
        Ok(AdmissionOutcome::Committed(sequence))
    }
}
