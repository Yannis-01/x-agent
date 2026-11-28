//! 校验当前人工维护完整提交的证明。

use super::*;
use crate::storage::{
    attachment_gc::is_file_digest, core::read_snapshot, read_pool::ReadPool,
    runtime_health::validate_critical_schema,
};
use std::path::Path;

#[derive(Debug, Clone, Eq, PartialEq)]
pub struct OperatorMaintenanceProof {
    pub revision: u64,
    pub digest: String,
}

impl SqliteStore {
    /// 验证主库的同一持久快照，返回可在离线命令中重验的人工维护证明。
    pub fn operator_maintenance_proof(&self) -> StorageResult<OperatorMaintenanceProof> {
        self.require_runtime_writable()?;
        self.with_read_transaction(read_proof)
    }

    /// 使用正常只读连接读取 WAL 和主库，不创建数据库、不执行迁移。
    pub fn read_operator_maintenance_proof(
        path: impl AsRef<Path>,
    ) -> StorageResult<OperatorMaintenanceProof> {
        ReadPool::new(path.as_ref(), 1)?.read(None::<fn() -> bool>, |connection| {
            read_snapshot(connection, read_proof)
        })
    }
}

fn read_proof(tx: &rusqlite::Transaction<'_>) -> StorageResult<OperatorMaintenanceProof> {
    validate_critical_schema(tx)?;
    let current = read_state(tx)?;
    if current.phase != OperatorMaintenancePhase::Maintenance {
        return Err(conflict());
    }
    let revision = sqlite_revision(current.revision)?;
    let command = load_command(tx, "revision", &revision)?.ok_or_else(invalid_state)?;
    if command.action != OperatorMaintenanceAction::Enter
        || command.state != current
        || command.expected_revision.checked_add(1) != Some(current.revision)
        || !is_file_digest(&command.key_digest)
        || !is_file_digest(&command.token_digest)
        || !valid_text(&command.request_id)
    {
        return Err(invalid_state());
    }
    let details = audit_details_digest(&command);
    let confirmed = verified_audit(tx, &command, "confirmed", &details)?;
    let completed = verified_audit(tx, &command, "completed", &details)?;
    let evidence = serde_json::json!([
        "codeagent.operator_maintenance.v1",
        current.revision,
        details,
        confirmed,
        completed
    ]);
    Ok(OperatorMaintenanceProof {
        revision: current.revision,
        digest: hash(evidence.to_string().as_bytes()),
    })
}

fn verified_audit(
    db: &Connection,
    command: &StoredCommand,
    decision: &str,
    details: &str,
) -> StorageResult<(String, String)> {
    // 确认和完成各有独立记录，但都必须绑定当前选版的完整命令摘要。
    db.query_row(
        "SELECT occurred_at, retention_until FROM audit_records
          WHERE audit_id=?1 AND request_id=?2 AND action='maintenance.enter' AND decision=?3
            AND trace_id=?4 AND details_digest=?4 AND resource='service'
            AND subject_id='local-user' AND device_id IS NULL
            AND typeof(occurred_at)='text' AND typeof(retention_until)='text'
            AND julianday(occurred_at) IS NOT NULL
            AND julianday(retention_until) = julianday(occurred_at, '+90 days')",
        params![
            audit_id(command.state.revision, decision),
            command.request_id,
            decision,
            details
        ],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )
    .optional()?
    .ok_or_else(invalid_state)
}
