//! 当前可写主库的故障锁存。备份副本和测试库默认没有运行时锁存。

use crate::storage::{SqliteStore, StorageError, StorageResult};
use rusqlite::{Connection, Error, ErrorCode};
use std::sync::{
    Arc, OnceLock,
    atomic::{AtomicI64, AtomicU8, Ordering},
};

#[cfg(test)]
#[path = "../../tests/unit/storage/runtime_health/tests.rs"]
mod tests;

pub use agent_runtime_contracts::recovery::RuntimeStorageFault;

/// 日志 target。
const LOG_TARGET: &str = "codeagent_storage";

/// 故障的稳定分类，避免把错误原文带进日志。
fn fault_category(fault: RuntimeStorageFault) -> &'static str {
    match fault {
        RuntimeStorageFault::Corrupt => "database_corrupt",
        RuntimeStorageFault::DiskFull => "disk_full",
        RuntimeStorageFault::CriticalSchemaMissing => "critical_schema_missing",
    }
}

/// 故障类别在锁存单元里的编码；`NO_FAULT` 表示还没有记过"未锁存"提示。
const NO_FAULT: u8 = u8::MAX;

fn fault_code(fault: RuntimeStorageFault) -> u8 {
    match fault {
        RuntimeStorageFault::Corrupt => 0,
        RuntimeStorageFault::DiskFull => 1,
        RuntimeStorageFault::CriticalSchemaMissing => 2,
    }
}

pub(super) struct RuntimeHealth {
    fault: OnceLock<RuntimeStorageFault>,
    /// 已提示过"未能锁存"的故障类别。首个故障锁存后，同一未锁存类别会在每次
    /// 读写失败时重复出现，只提示一次。
    logged_fault: AtomicU8,
    schema_version: AtomicI64,
}

impl StorageError {
    pub fn runtime_fault_kind(&self) -> Option<RuntimeStorageFault> {
        match self {
            Self::RuntimeFault(fault) => Some(*fault),
            Self::Sqlite(Error::SqliteFailure(cause, _)) => match cause.code {
                ErrorCode::DatabaseCorrupt | ErrorCode::NotADatabase => {
                    Some(RuntimeStorageFault::Corrupt)
                }
                ErrorCode::DiskFull => Some(RuntimeStorageFault::DiskFull),
                _ => None,
            },
            _ => None,
        }
    }
}

impl SqliteStore {
    /// 服务只对活动主库启用。所有后续 clone 共享首次确认的故障。
    pub fn with_runtime_health(mut self) -> Self {
        if self.runtime_health.is_none() {
            self.runtime_health = Some(Arc::new(RuntimeHealth {
                fault: OnceLock::new(),
                logged_fault: AtomicU8::new(NO_FAULT),
                schema_version: AtomicI64::new(i64::MIN),
            }));
        }
        self
    }

    pub fn runtime_fault(&self) -> Option<RuntimeStorageFault> {
        self.runtime_health.as_ref()?.fault.get().copied()
    }

    pub(super) fn require_runtime_writable(&self) -> StorageResult<()> {
        self.runtime_fault()
            .map_or(Ok(()), |fault| Err(StorageError::RuntimeFault(fault)))
    }

    pub(super) fn observe_runtime_result<T>(&self, result: StorageResult<T>) -> StorageResult<T> {
        if let (Some(health), Err(error)) = (&self.runtime_health, &result)
            && let Some(fault) = error.runtime_fault_kind()
        {
            let _ = health.fault.set(fault);
            // 每次读写失败都会走到这里：只有"新类别与已锁存类别不同"且该类别尚未提示过时
            // 才记一条，持续存在的同类故障不重复记录。
            if let Some(latched) = health.fault.get()
                && *latched != fault
                && health
                    .logged_fault
                    .swap(fault_code(fault), Ordering::Relaxed)
                    != fault_code(fault)
            {
                agent_telemetry::event!(Debug, "additional_runtime_storage_fault_not_latched");
                tracing::debug!(
                    target: LOG_TARGET,
                    latched_fault = fault_category(*latched),
                    "error.type" = fault_category(fault),
                    "additional_runtime_storage_fault_not_latched"
                );
            }
        }
        result
    }

    /// 运行时只做有界元数据检查。DDL 改变后才重新枚举迁移声明的对象。
    pub fn check_runtime_schema(&self) -> StorageResult<()> {
        self.require_runtime_writable()?;
        self.with_read_transaction(|connection| self.check_turn_schema(connection))
    }

    pub(super) fn check_turn_schema(&self, connection: &Connection) -> StorageResult<()> {
        let Some(health) = &self.runtime_health else {
            return Ok(());
        };
        self.require_runtime_writable()?;
        let version: i64 =
            connection.pragma_query_value(None, "schema_version", |row| row.get(0))?;
        if health.schema_version.load(Ordering::Acquire) != version {
            validate_critical_schema(connection)?;
            health.schema_version.store(version, Ordering::Release);
        }
        Ok(())
    }

    /// 对已完成迁移的启动主库验证预期对象。SQLite 页检查无法发现正常 DROP 的索引。
    pub fn validate_critical_schema(&self) -> StorageResult<()> {
        self.with_read_transaction(|connection| validate_critical_schema(connection))
    }
}

pub(super) fn validate_critical_schema(connection: &Connection) -> StorageResult<()> {
    let missing: bool = connection.query_row(
        "WITH expected(name, kind, target) AS (VALUES
              ('idx_sessions_workspace_state','index','sessions'),
              ('idx_turns_session_state','index','turns'),
              ('idx_events_session_type','index','events'),
              ('idx_event_cursors_session_sequence','index','event_cursors'),
              ('memory_documents_fts','table','memory_documents_fts'),
              ('prevent_deleted_session_identity_reuse','trigger','sessions'),
              ('session_delete_challenges_expiry','index','session_delete_challenges'),
              ('session_artifact_gc_jobs_schedule','index','session_artifact_gc_jobs'),
              ('idx_audit_retention_due','index','audit_records'),
              ('plugin_admin_pending_route','index','plugin_admin_intents'),
              ('plugin_admin_route_history','index','plugin_admin_intents'),
              ('plugin_state_migration_rollback','index','plugin_state_migrations'),
              ('notification_event_subject','index','notifications'),
              ('notification_inbox_subject','index','notifications'),
              ('notification_ack_idempotency','index','notification_acknowledgements'),
              ('plugin_state_calls_turn_idx','index','plugin_state_call_receipts'),
              ('model_credentials_active_scope','index','model_credential_versions'),
              ('model_credentials_scope_state','index','model_credential_versions'),
              ('snapshot_pending_sessions','table','snapshot_pending_sessions'),
              ('events_snapshot_pending','trigger','events'),
              ('session_event_heads','table','session_event_heads'),
              ('track_committed_session_event','trigger','events'),
              ('session_recovery','table','session_recovery'),
              ('plugin_install_audit_receipts','table','plugin_install_audit_receipts'),
              ('operator_maintenance_state','table','operator_maintenance_state'),
              ('operator_maintenance_commands','table','operator_maintenance_commands'),
              ('session_model_selections','table','session_model_selections'),
              ('session_model_switch_history','table','session_model_switch_history'),
              ('turn_text_provider_bindings','table','turn_text_provider_bindings'),
              ('personal_default_models','table','personal_default_models')
         )
         SELECT EXISTS (
             SELECT 1 FROM expected e LEFT JOIN main.sqlite_schema s
             ON s.name=e.name AND s.type=e.kind AND s.tbl_name=e.target
             WHERE s.name IS NULL
         ) OR (
             SELECT count(*) FROM pragma_table_info('turn_text_provider_bindings')
             WHERE name IN ('provider_id', 'model_id', 'model_name', 'selection_revision', 'selection_source')
         ) <> 5",
        [],
        |row| row.get(0),
    )?;
    if missing {
        return Err(StorageError::RuntimeFault(
            RuntimeStorageFault::CriticalSchemaMissing,
        ));
    }
    Ok(())
}
