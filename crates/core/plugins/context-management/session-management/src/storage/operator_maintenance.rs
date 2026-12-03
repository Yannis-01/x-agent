//! 持久人工维护选版和确认回执。

use crate::storage::{SqliteStore, StorageError, StorageResult};
use rusqlite::{Connection, OptionalExtension, ToSql, params};
use sha2::{Digest, Sha256};

mod proof;
pub use proof::OperatorMaintenanceProof;

pub use agent_runtime_contracts::maintenance::*;

struct StoredCommand {
    key_digest: String,
    request_id: String,
    token_digest: String,
    expected_revision: u64,
    action: OperatorMaintenanceAction,
    state: OperatorMaintenanceState,
}

impl SqliteStore {
    pub fn operator_maintenance_state(&self) -> StorageResult<OperatorMaintenanceState> {
        self.with_read_connection(read_state)
    }

    /// 预览可提前报告冲突，最终占用由确认事务中的唯一约束执行。
    pub fn operator_maintenance_request_id_used(&self, request_id: &str) -> StorageResult<bool> {
        if !valid_text(request_id) {
            return Err(conflict());
        }
        self.with_read_connection(|db| {
            Ok(db.query_row(
                "SELECT EXISTS(SELECT 1 FROM operator_maintenance_commands WHERE request_id=?1)",
                [request_id],
                |row| row.get(0),
            )?)
        })
    }

    pub fn operator_maintenance_receipt(
        &self,
        key: &str,
    ) -> StorageResult<Option<OperatorMaintenanceReceipt>> {
        if !valid_text(key) {
            return Err(conflict());
        }
        let digest = hash(key.as_bytes());
        self.with_read_connection(|db| {
            Ok(
                load_command(db, "key_digest", &digest)?.map(|record| OperatorMaintenanceReceipt {
                    request_id: record.request_id,
                    idempotency_key: key.to_owned(),
                    expected_revision: record.expected_revision,
                    action: record.action,
                    token_digest: record.token_digest,
                    state: record.state,
                }),
            )
        })
    }

    /// 只消费经过应用层二次确认的命令。持久边界先于运行时停止或恢复接纳。
    pub fn begin_operator_maintenance(
        &self,
        command: OperatorMaintenanceCommand<'_>,
    ) -> StorageResult<OperatorMaintenanceState> {
        if !valid_text(command.request_id)
            || !valid_text(command.idempotency_key)
            || !crate::storage::attachment_gc::is_file_digest(command.token_digest)
        {
            return Err(conflict());
        }
        let key_digest = hash(command.idempotency_key.as_bytes());
        self.with_durable_immediate_write_transaction(|tx| {
            let current = read_state(tx)?;
            if let Some(previous) = load_command(tx, "key_digest", &key_digest)? {
                if previous.request_id != command.request_id
                    || previous.expected_revision != command.expected_revision
                    || previous.action != command.action
                    || previous.token_digest != command.token_digest
                {
                    return Err(StorageError::DuplicateIdempotency);
                }
                return Ok(previous.state);
            }
            if current.revision != command.expected_revision {
                return Err(conflict());
            }
            use OperatorMaintenancePhase::{Draining, Maintenance, Ready};
            let phase = match (command.action, current.phase) {
                (OperatorMaintenanceAction::Enter, Ready | Draining) => Draining,
                (OperatorMaintenanceAction::Exit, Maintenance) => Ready,
                _ => return Err(conflict()),
            };
            let revision = current.revision.checked_add(1).ok_or_else(conflict)?;
            let next = OperatorMaintenanceState { revision, phase };
            let record = StoredCommand {
                key_digest,
                request_id: command.request_id.into(),
                token_digest: command.token_digest.into(),
                expected_revision: command.expected_revision,
                action: command.action,
                state: next,
            };
            if tx.execute(
                "INSERT INTO operator_maintenance_commands
                    (revision,key_digest,request_id,expected_revision,action,token_digest,phase)
                 VALUES(?1,?2,?3,?4,?5,?6,?7)
                 ON CONFLICT(request_id) DO NOTHING",
                params![
                    sqlite_revision(revision)?,
                    record.key_digest,
                    record.request_id,
                    sqlite_revision(current.revision)?,
                    command.action.as_str(),
                    command.token_digest,
                    phase.as_str()
                ],
            )? != 1
            {
                return Err(conflict());
            }
            update_state(tx, current, next)?;
            let decision = if phase == Draining {
                "confirmed"
            } else {
                "completed"
            };
            audit(tx, &record, decision)?;
            Ok(next)
        })
    }

    /// 只有当前已排空的 Enter 修订可以确认快照及维护就绪，旧任务不能更新新一轮状态。
    pub fn complete_operator_maintenance(
        &self,
        revision: u64,
    ) -> StorageResult<OperatorMaintenanceState> {
        self.with_durable_immediate_write_transaction(|tx| {
            use OperatorMaintenancePhase::{Draining, Maintenance};
            let current = read_state(tx)?;
            if current.revision != revision {
                return Err(conflict());
            }
            if current.phase == Maintenance {
                return Ok(current);
            }
            if current.phase != Draining {
                return Err(conflict());
            }
            let stored_revision = sqlite_revision(revision)?;
            let record =
                load_command(tx, "revision", &stored_revision)?.ok_or_else(invalid_state)?;
            let next = OperatorMaintenanceState {
                revision,
                phase: Maintenance,
            };
            if tx.execute(
                "UPDATE operator_maintenance_commands SET phase='maintenance'
                 WHERE revision=?1 AND action='enter' AND phase='draining'",
                [stored_revision],
            )? != 1
            {
                return Err(invalid_state());
            }
            update_state(tx, current, next)?;
            audit(tx, &record, "completed")?;
            Ok(next)
        })
    }
}

fn read_state(db: &Connection) -> StorageResult<OperatorMaintenanceState> {
    let row = db
        .query_row(
            "SELECT revision, phase FROM operator_maintenance_state s WHERE singleton=1
         AND revision=(SELECT COALESCE(MAX(revision),0) FROM operator_maintenance_commands)
         AND (revision=0 OR EXISTS (SELECT 1 FROM operator_maintenance_commands c
               WHERE c.revision=s.revision AND c.phase=s.phase))",
            [],
            |row| Ok((row.get(0)?, row.get::<_, String>(1)?)),
        )
        .optional()?
        .ok_or_else(invalid_state)?;
    decode_state(row.0, &row.1)
}

fn load_command(
    db: &Connection,
    column: &str,
    value: &dyn ToSql,
) -> StorageResult<Option<StoredCommand>> {
    let row = db.query_row(
        &format!("SELECT key_digest, request_id, token_digest, expected_revision, action, revision, phase
                 FROM operator_maintenance_commands WHERE {column}=?1"),
        [value],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get::<_, i64>(3)?,
            row.get::<_, String>(4)?, row.get(5)?, row.get::<_, String>(6)?)),
    ).optional()?;
    row.map(
        |(key_digest, request_id, token_digest, expected, action, revision, phase)| {
            let action = match action.as_str() {
                "enter" => OperatorMaintenanceAction::Enter,
                "exit" => OperatorMaintenanceAction::Exit,
                _ => return Err(invalid_state()),
            };
            Ok(StoredCommand {
                key_digest,
                request_id,
                token_digest,
                expected_revision: u64::try_from(expected).map_err(|_| invalid_state())?,
                action,
                state: decode_state(revision, &phase)?,
            })
        },
    )
    .transpose()
}

fn decode_state(revision: i64, phase: &str) -> StorageResult<OperatorMaintenanceState> {
    let phase = match phase {
        "ready" => OperatorMaintenancePhase::Ready,
        "draining" => OperatorMaintenancePhase::Draining,
        "maintenance" => OperatorMaintenancePhase::Maintenance,
        _ => return Err(invalid_state()),
    };
    Ok(OperatorMaintenanceState {
        revision: u64::try_from(revision).map_err(|_| invalid_state())?,
        phase,
    })
}

fn update_state(
    db: &Connection,
    current: OperatorMaintenanceState,
    next: OperatorMaintenanceState,
) -> StorageResult<()> {
    if db.execute(
        "UPDATE operator_maintenance_state SET revision=?3, phase=?4
         WHERE singleton=1 AND revision=?1 AND phase=?2",
        params![
            sqlite_revision(current.revision)?,
            current.phase.as_str(),
            sqlite_revision(next.revision)?,
            next.phase.as_str()
        ],
    )? != 1
    {
        return Err(conflict());
    }
    Ok(())
}

fn audit(db: &Connection, record: &StoredCommand, decision: &str) -> StorageResult<()> {
    let digest = audit_details_digest(record);
    let audit_id = audit_id(record.state.revision, decision);
    db.execute(
        "INSERT INTO audit_records(audit_id,occurred_at,trace_id,request_id,subject_id,
            action,resource,decision,details_digest,retention_until)
         VALUES(?1,strftime('%Y-%m-%dT%H:%M:%fZ','now'),?2,?3,'local-user',?4,
            'service',?5,?2,strftime('%Y-%m-%dT%H:%M:%fZ','now','+90 days'))",
        params![
            audit_id,
            digest,
            record.request_id,
            format!("maintenance.{}", record.action.as_str()),
            decision
        ],
    )?;
    Ok(())
}

fn audit_details_digest(record: &StoredCommand) -> String {
    let details = serde_json::json!([
        record.key_digest,
        record.request_id,
        record.expected_revision,
        record.action.as_str(),
        record.token_digest
    ]);
    hash(details.to_string().as_bytes())
}

fn audit_id(revision: u64, decision: &str) -> String {
    format!("operator-maintenance:{revision}:{decision}")
}

fn hash(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn valid_text(value: &str) -> bool {
    !value.trim().is_empty() && value.len() <= 256 && !value.chars().any(char::is_control)
}

fn sqlite_revision(revision: u64) -> StorageResult<i64> {
    i64::try_from(revision).map_err(|_| conflict())
}

fn invalid_state() -> StorageError {
    StorageError::Recovery("operator maintenance state is inconsistent".into())
}

fn conflict() -> StorageError {
    StorageError::Conflict("operator maintenance command conflicts".into())
}

fn store_error(error: StorageError) -> MaintenanceStoreError {
    match error {
        StorageError::Conflict(_) | StorageError::DuplicateIdempotency => {
            MaintenanceStoreError::Conflict
        }
        other => MaintenanceStoreError::Unavailable(Box::new(other)),
    }
}
impl MaintenanceStore for SqliteStore {
    fn operator_maintenance_state(
        &self,
    ) -> Result<OperatorMaintenanceState, MaintenanceStoreError> {
        self.operator_maintenance_state().map_err(store_error)
    }
    fn operator_maintenance_request_id_used(
        &self,
        request_id: &str,
    ) -> Result<bool, MaintenanceStoreError> {
        self.operator_maintenance_request_id_used(request_id)
            .map_err(store_error)
    }
    fn operator_maintenance_receipt(
        &self,
        key: &str,
    ) -> Result<Option<OperatorMaintenanceReceipt>, MaintenanceStoreError> {
        self.operator_maintenance_receipt(key).map_err(store_error)
    }
    fn begin_operator_maintenance(
        &self,
        command: OperatorMaintenanceCommand<'_>,
    ) -> Result<OperatorMaintenanceState, MaintenanceStoreError> {
        self.begin_operator_maintenance(command)
            .map_err(store_error)
    }
    fn complete_operator_maintenance(
        &self,
        revision: u64,
    ) -> Result<OperatorMaintenanceState, MaintenanceStoreError> {
        self.complete_operator_maintenance(revision)
            .map_err(store_error)
    }
    fn runtime_fault(&self) -> Option<agent_runtime_contracts::recovery::RuntimeStorageFault> {
        self.runtime_fault()
    }
    fn current_utc_timestamp(&self) -> Result<String, MaintenanceStoreError> {
        self.current_utc_timestamp().map_err(store_error)
    }
    fn list_session_ids(&self) -> Result<Vec<String>, MaintenanceStoreError> {
        self.list_session_ids().map_err(store_error)
    }
    fn event_head(&self, session: &str) -> Result<Option<i64>, MaintenanceStoreError> {
        self.event_head(session).map_err(store_error)
    }
}
