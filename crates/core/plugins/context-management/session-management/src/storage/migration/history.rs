//! SQLx 迁移历史、备份判定与审计记录。

use super::{EmbeddedMigrations, migration_error};
use crate::storage::{SqliteStore, StorageResult};
use futures_executor::block_on;
use rusqlite::{Connection, OpenFlags};
use sqlx_core::{
    migrate::{MigrateError, Migration, Migrator},
    query::query,
    query_as::query_as,
    query_scalar::query_scalar,
};
use sqlx_sqlite::SqliteConnection;
use std::path::Path;

const FIRST_LEGACY_MODEL_VERSION: i64 = 37;
const LAST_LEGACY_MODEL_VERSION: i64 = 42;
const SELECT_HISTORY: &str =
    "SELECT version, success, checksum FROM _sqlx_migrations ORDER BY version";
type HistoryEntry = (i64, bool, Vec<u8>);

impl SqliteStore {
    /// 在独立启动副本上验证现有迁移历史，判定是否需要先准备迁移备份。
    pub fn needs_startup_migration_backup(path: impl AsRef<Path>) -> StorageResult<bool> {
        // 仅打开启动私有副本，允许 SQLite 在检查历史前处理副本内的热回滚日志。
        let connection = Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )?;
        let table: bool = connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type = 'table' AND name = '_sqlx_migrations')",
            [],
            |row| row.get(0),
        )?;
        if !table {
            return Ok(connection.query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type = 'table'
                               AND substr(name, 1, 7) <> 'sqlite_')",
                [],
                |row| row.get(0),
            )?);
        }
        let migrator = block_on(Migrator::new(EmbeddedMigrations)).map_err(migration_error)?;
        let history = connection
            .prepare(SELECT_HISTORY)?
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?
            .collect::<Result<Vec<HistoryEntry>, _>>()?;
        validate_history(&migrator, &history).map_err(migration_error)?;
        Ok(history.len() < migration_count(&migrator))
    }
}

fn migration_at(migrator: &Migrator, version: i64) -> Result<&Migration, MigrateError> {
    migrator
        .iter()
        .find(|entry| entry.version == version && !entry.migration_type.is_down_migration())
        .ok_or(MigrateError::VersionMissing(version))
}

fn validate_history(
    migrator: &Migrator,
    history: &[HistoryEntry],
) -> Result<Option<i64>, MigrateError> {
    // 本地模型迁移 037–042 的 SQL 内容原样移到 038–043。
    // 只有旧 037 的校验和匹配模型建表脚本，且后续记录连续并逐条匹配，才接受旧编号。
    let legacy_model_history = history.iter().any(|(version, _, checksum)| {
        *version == FIRST_LEGACY_MODEL_VERSION
            && migration_at(migrator, FIRST_LEGACY_MODEL_VERSION + 1)
                .is_ok_and(|entry| checksum == entry.checksum.as_ref())
    });
    let mut legacy_end = None;
    for (version, success, checksum) in history {
        let version = *version;
        if !success {
            return Err(MigrateError::Dirty(version));
        }
        let canonical_version = if legacy_model_history && version >= FIRST_LEGACY_MODEL_VERSION {
            if version > LAST_LEGACY_MODEL_VERSION
                || version != legacy_end.map_or(FIRST_LEGACY_MODEL_VERSION, |end| end + 1)
            {
                return Err(MigrateError::VersionMismatch(version));
            }
            legacy_end = Some(version);
            version + 1
        } else {
            version
        };
        if checksum != migration_at(migrator, canonical_version)?.checksum.as_ref() {
            return Err(MigrateError::VersionMismatch(version));
        }
    }
    Ok(legacy_end)
}

pub(super) fn migration_count(migrator: &Migrator) -> usize {
    migrator
        .iter()
        .filter(|migration| !migration.migration_type.is_down_migration())
        .count()
}

pub(super) async fn read_history(
    connection: &mut SqliteConnection,
) -> Result<Vec<HistoryEntry>, sqlx_core::Error> {
    let has_history: bool = query_scalar(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type = 'table' AND name = '_sqlx_migrations')",
    )
    .fetch_one(&mut *connection)
    .await?;
    if has_history {
        return query_as(SELECT_HISTORY).fetch_all(connection).await;
    }
    Ok(Vec::new())
}

pub(super) async fn reconcile_history(
    connection: &mut SqliteConnection,
    migrator: &Migrator,
    history: &[HistoryEntry],
) -> Result<(), MigrateError> {
    if let Some(end) = validate_history(migrator, history)? {
        // 倒序腾出 037。外层写事务同时提交编号修正、待执行脚本和 schema_migrations 镜像。
        for version in (FIRST_LEGACY_MODEL_VERSION..=end).rev() {
            query("UPDATE _sqlx_migrations SET version = ?1 WHERE version = ?2")
                .bind(version + 1)
                .bind(version)
                .execute(&mut *connection)
                .await?;
        }
    }
    Ok(())
}

pub(super) async fn record_migration(
    connection: &mut SqliteConnection,
    migrator: &Migrator,
) -> Result<(), sqlx_core::Error> {
    use sha2::{Digest, Sha256};
    let mut digest = Sha256::new();
    for migration in migrator
        .iter()
        .filter(|entry| !entry.migration_type.is_down_migration())
    {
        digest.update(migration.version.to_be_bytes());
        digest.update(migration.checksum.as_ref());
    }
    let checksum = format!("{:x}", digest.finalize());
    let audit_id = format!("schema-migration:{checksum}");
    // 成功应用旧库升级时的维护审计与脚本版本一起写入，重复启动不会追加记录。
    query(
        "INSERT INTO audit_records(audit_id, occurred_at, trace_id, request_id, subject_id,
          action, resource, decision, details_digest, retention_until)
         VALUES (?1, strftime('%Y-%m-%dT%H:%M:%fZ','now'), ?1, ?1, 'local-user',
          'schema_migration', 'sqlite_schema', 'Applied', ?2,
          strftime('%Y-%m-%dT%H:%M:%fZ','now','+90 days'))
         ON CONFLICT(audit_id) DO NOTHING",
    )
    .bind(audit_id)
    .bind(checksum)
    .execute(connection)
    .await?;
    Ok(())
}
