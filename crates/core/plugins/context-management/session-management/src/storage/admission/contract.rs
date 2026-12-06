//! 将中立接纳计划映射为同一个 SQLite 写事务。

use super::{AdmissionOutcome, MessageTurnAdmission};
use crate::storage::{
    SnapshotTrigger, SqliteStore, StorageError, StorageResult,
    model_selection_port::require_visible_session,
    provider_observation::ProviderConfigBinding,
    session_recovery::read_session_recovery,
    turn_state::{TurnVersion, TurnWrite},
};
use agent_runtime_contracts::{
    AdmissionVersion, TurnAdmissionError, TurnAdmissionPlan, TurnAdmissionReceipt,
    TurnAdmissionRequest, TurnAdmissionStore, TurnAdmissionWrite,
};
use core_contracts::TurnState;
use model_selection_storage::sqlite::{read_selection, write_turn_model_binding};
use rusqlite::{Connection, OptionalExtension, params};

impl TurnAdmissionStore for SqliteStore {
    fn queue_capacity(&self) -> usize {
        self.queue_limit()
    }

    fn check_admission_health(&self) -> Result<(), TurnAdmissionError> {
        if self.runtime_fault().is_some() {
            return Err(TurnAdmissionError::MaintenanceRequired);
        }
        Ok(())
    }

    fn inspect_admission(
        &self,
        request: TurnAdmissionRequest<'_>,
    ) -> Result<Option<TurnAdmissionReceipt>, TurnAdmissionError> {
        self.check_admission_health()?;
        let capabilities = encode_capabilities(request)?;
        let requested_model = encode_requested_model(request)?;
        self.with_read_transaction(|db| {
            require_scope(db, request)?;
            let replay = read_receipt(db, request, &capabilities, requested_model.as_deref())?;
            if replay.is_none() {
                require_recovered(db, request)?;
            }
            Ok(replay)
        })
        .map_err(admission_error)
    }

    fn commit_admission(
        &self,
        plan: TurnAdmissionPlan<'_>,
    ) -> Result<TurnAdmissionWrite, TurnAdmissionError> {
        self.commit_admission_with_model_name(plan, None)
    }
}

impl SqliteStore {
    /// 在主库中受理 Turn，同时保存模型绑定及其可选显示名。
    pub fn commit_admission_with_model_name(
        &self,
        plan: TurnAdmissionPlan<'_>,
        model_name: Option<&str>,
    ) -> Result<TurnAdmissionWrite, TurnAdmissionError> {
        self.check_admission_health()?;
        let request = plan.request;
        let capabilities = encode_capabilities(request)?;
        let requested_model = encode_requested_model(request)?;
        let session_id = request.submission.session_id.as_str();
        let saved = self
            .with_immediate_write_transaction(|db| {
                self.check_turn_schema(db)?;
                // 归属、幂等、写入与队首提升共享同一个主库快照。
                require_scope(db, request)?;
                if let Some(replay) =
                    read_receipt(db, request, &capabilities, requested_model.as_deref())?
                {
                    return Ok(WriteReceipt::Replayed(replay));
                }
                require_recovered(db, request)?;
                if let Some(explicit) = request.submission.model.as_ref() {
                    if plan.model.is_none_or(|model| model.selected != explicit) {
                        return Err(StorageError::TurnConflict);
                    }
                }
                if let Some(model) = plan.model {
                    if plan.provider.is_none() {
                        return Err(StorageError::TurnConflict);
                    }
                    if requested_model.is_none() {
                        let stored = read_selection(db, session_id)?;
                        if stored.as_ref().map(|stored| &stored.model) != model.expected
                            || stored.as_ref().map(|stored| stored.revision)
                                != model.expected_revision
                        {
                            return Err(StorageError::TurnConflict);
                        }
                    }
                }
                let now =
                    db.query_row("SELECT strftime('%Y-%m-%dT%H:%M:%fZ', 'now')", [], |row| {
                        row.get::<_, String>(0)
                    })?;
                let message_id = format!("{}-input", plan.turn_id);
                let queue_id = format!("queue-{}", plan.turn_id);
                let provider_digest = plan.provider.map(|pin| encode_digest(&pin.config_digest));
                let provider =
                    plan.provider
                        .zip(provider_digest.as_deref())
                        .map(|(pin, config_digest)| ProviderConfigBinding {
                            plugin_id: pin.plugin_id,
                            plugin_version: pin.plugin_version,
                            config_digest,
                        });
                let promotion = plan
                    .promotion
                    .map(|promotion| {
                        if promotion.session_id != session_id
                            || promotion.before.state != TurnState::Admitted
                            || promotion.after.state != TurnState::Running
                        {
                            return Err(StorageError::TurnConflict);
                        }
                        Ok(TurnWrite {
                            turn_id: promotion.turn_id,
                            session_id,
                            before: stored_version(promotion.before)?,
                            after: stored_version(promotion.after)?,
                        })
                    })
                    .transpose()?;
                let selection_source = if requested_model.is_some() {
                    "sdk_override"
                } else if plan.model.is_some_and(|model| model.expected.is_some()) {
                    "session"
                } else {
                    "default"
                };
                let model_binding = plan.model.map(|model| {
                    serde_json::json!({
                        "selected": model.selected,
                        "selection_revision": model.expected_revision,
                        "source": selection_source,
                    })
                    .to_string()
                });
                let result = self.admit_in_transaction(
                    db,
                    MessageTurnAdmission {
                        turn_id: plan.turn_id,
                        session_id,
                        branch_id: request.branch_id,
                        input_message_id: &message_id,
                        config_snapshot_id: "config-default",
                        plugin_versions_json: "{}",
                        secret_reference_versions_json: "{}",
                        budget_snapshot_json: "{}",
                        queue_entry_id: &queue_id,
                        request_id: request.submission.request_id.as_str(),
                        idempotency_key: request.submission.idempotency_key.as_str(),
                        input_reference: &message_id,
                        role: "user",
                        content_json: Some(&request.submission.input),
                        content_digest: "runtime-input",
                        now: &now,
                    },
                    Some((stored_version(plan.version)?, &capabilities, promotion)),
                    plan.model_credential_scope,
                    provider,
                    model_binding.as_deref(),
                )?;
                let AdmissionOutcome::Committed(queue_sequence) = result else {
                    return Err(StorageError::DuplicateIdempotency);
                };
                if let Some(model) = plan.model
                    && !write_turn_model_binding(
                        db,
                        plan.turn_id,
                        model.selected,
                        model.expected_revision,
                        selection_source,
                        model_name,
                    )?
                {
                    return Err(StorageError::TurnConflict);
                }
                if let Some(model) = requested_model.as_deref() {
                    db.execute(
                        "UPDATE turn_admission_receipts SET requested_model_json = ?2
                         WHERE queue_entry_id = ?1",
                        params![queue_id, model],
                    )?;
                }
                Ok(WriteReceipt::Committed {
                    receipt: TurnAdmissionReceipt {
                        turn_id: plan.turn_id.to_owned(),
                        session_id: session_id.to_owned(),
                        branch_id: request.branch_id.to_owned(),
                        queue_sequence,
                        version: plan.version,
                    },
                    now,
                })
            })
            .map_err(admission_error)?;

        match saved {
            WriteReceipt::Replayed(receipt) => Ok(TurnAdmissionWrite::Replayed(receipt)),
            WriteReceipt::Committed { receipt, now } => {
                // 主事务已经提交。同步阈值快照适用于没有后台通知的调用路径。
                let snapshot_error = if self.has_snapshot_commit_notifier() {
                    None
                } else {
                    self.capture_snapshot(
                        session_id,
                        &format!("{}:snapshot", plan.turn_id),
                        "v1",
                        SnapshotTrigger::Threshold,
                        &now,
                    )
                    .err()
                    .map(Into::into)
                };
                Ok(TurnAdmissionWrite::Committed {
                    receipt,
                    snapshot_error,
                })
            }
        }
    }
}

enum WriteReceipt {
    Committed {
        receipt: TurnAdmissionReceipt,
        now: String,
    },
    Replayed(TurnAdmissionReceipt),
}

fn require_scope(db: &Connection, request: TurnAdmissionRequest<'_>) -> StorageResult<()> {
    require_visible_session(db, request.submission.session_id.as_str(), request.scope)
}

fn require_recovered(db: &Connection, request: TurnAdmissionRequest<'_>) -> StorageResult<()> {
    if read_session_recovery(db, request.submission.session_id.as_str())?
        .is_some_and(|recovery| recovery.is_isolated())
    {
        Err(StorageError::SessionRecoveryRequired)
    } else {
        Ok(())
    }
}

fn read_receipt(
    db: &Connection,
    request: TurnAdmissionRequest<'_>,
    capabilities: &str,
    requested_model: Option<&str>,
) -> StorageResult<Option<TurnAdmissionReceipt>> {
    let submit = request.submission;
    let record = db
        .query_row(
            "SELECT t.turn_id, q.queue_sequence,
                    COALESCE(r.admitted_state, 'Admitted'),
                    COALESCE(r.admitted_version, 1),
                    CASE WHEN q.request_id = ?3 AND m.content_json IS ?4 AND t.branch_id = ?6
                         AND COALESCE(r.client_capabilities_json, '[]') = ?5
                         AND r.requested_model_json IS ?7
                         AND (r.turn_id IS NULL OR r.turn_id = t.turn_id)
                         THEN 1 ELSE 0 END
             FROM queue_entries q
             LEFT JOIN turn_admission_receipts r ON r.queue_entry_id = q.queue_entry_id
             LEFT JOIN turn_queue_links l ON l.queue_entry_id = q.queue_entry_id
                 AND (SELECT COUNT(*) FROM turn_queue_links WHERE queue_entry_id = q.queue_entry_id) = 1
             LEFT JOIN turns t ON t.session_id = q.session_id AND t.turn_id = l.turn_id
             LEFT JOIN messages m ON m.message_id = t.input_message_id
                 AND m.session_id = q.session_id AND m.role = 'user' AND m.branch_id = t.branch_id
             WHERE q.session_id = ?1 AND q.idempotency_key = ?2",
            params![
                submit.session_id.as_str(),
                submit.idempotency_key.as_str(),
                submit.request_id.as_str(),
                &submit.input,
                capabilities,
                request.branch_id,
                requested_model,
            ],
            |row| Ok((row.get::<_, Option<String>>(0)?, row.get(1)?,
                       row.get::<_, String>(2)?, row.get(3)?, row.get::<_, bool>(4)?)),
        )
        .optional()?;
    let Some((turn_id, queue_sequence, state, version, matches)) = record else {
        return Ok(None);
    };
    let Some(turn_id) = turn_id.filter(|_| matches) else {
        return Err(StorageError::DuplicateIdempotency);
    };
    let state = match (state.as_str(), version) {
        ("Admitted", 1) => TurnState::Admitted,
        ("Running", 2) => TurnState::Running,
        _ => {
            return Err(StorageError::Recovery(
                "invalid Turn admission receipt".into(),
            ));
        }
    };
    Ok(Some(TurnAdmissionReceipt {
        turn_id,
        session_id: submit.session_id.to_string(),
        branch_id: request.branch_id.to_owned(),
        queue_sequence,
        version: AdmissionVersion { state, version },
    }))
}

fn encode_capabilities(request: TurnAdmissionRequest<'_>) -> Result<String, TurnAdmissionError> {
    serde_json::to_string(&request.submission.client_capabilities)
        .map_err(|error| TurnAdmissionError::Unavailable(Some(error.into())))
}

fn encode_requested_model(
    request: TurnAdmissionRequest<'_>,
) -> Result<Option<String>, TurnAdmissionError> {
    request
        .submission
        .model
        .as_ref()
        .map(serde_json::to_string)
        .transpose()
        .map_err(|error| TurnAdmissionError::Unavailable(Some(error.into())))
}

fn encode_digest(digest: &[u8; 32]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    digest
        .iter()
        .flat_map(|&value| [HEX[usize::from(value >> 4)], HEX[usize::from(value & 15)]])
        .map(char::from)
        .collect()
}

fn stored_version(version: AdmissionVersion) -> StorageResult<TurnVersion<'static>> {
    let state = match version.state {
        TurnState::Admitted => "Admitted",
        TurnState::Running => "Running",
        _ => return Err(StorageError::TurnConflict),
    };
    Ok(TurnVersion {
        state,
        version: version.version,
    })
}

fn admission_error(error: StorageError) -> TurnAdmissionError {
    if error.runtime_fault_kind().is_some() {
        return TurnAdmissionError::MaintenanceRequired;
    }
    match error {
        StorageError::NotFound(resource) if resource == "session" => {
            TurnAdmissionError::SessionNotFound
        }
        StorageError::NotFound(resource) if resource == "branch" => {
            TurnAdmissionError::BranchNotFound
        }
        StorageError::DuplicateIdempotency => TurnAdmissionError::IdempotencyConflict,
        StorageError::TurnConflict => TurnAdmissionError::Conflict,
        StorageError::SessionRecoveryRequired => TurnAdmissionError::RecoveryRequired,
        StorageError::QueueFull => TurnAdmissionError::QueueFull,
        StorageError::WriteContention => TurnAdmissionError::Busy,
        other => TurnAdmissionError::Unavailable(Some(other.into())),
    }
}
